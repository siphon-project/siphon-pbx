//! The HEP collector: a UDP socket, a batching writer, and the daily housekeeping.
//!
//! siphon-sip and siphon-rtp send one datagram per SIP message and RTCP report. Each is parsed,
//! filed under its call and written in batches, because a call generates dozens of small packets and
//! one statement per packet would cost more than the capture is worth.
//!
//! A flood never becomes the database's problem: the socket hands packets to the writer through a
//! bounded queue, and when the queue is full packets are counted as dropped rather than queued
//! without end. Losing capture is always better than losing the PBX.

use std::net::SocketAddr;
use std::sync::Arc;
use std::time::{Duration, Instant};

use siphon_pbx_api::Metrics;
use siphon_pbx_core::capture::attribution::{self, Directory};
use siphon_pbx_core::capture::{self, NotFiled, Packet, hep};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::{instances, leader};
use tokio::net::UdpSocket;
use tokio::sync::mpsc;

/// The largest datagram HEP can arrive in.
const MAX_DATAGRAM: usize = 65_535;
/// How many packets wait for the writer before packets are dropped.
const QUEUE: usize = 8_192;
/// How many packets go into one statement.
const BATCH: usize = 256;
/// How long a partly filled batch waits before it is written anyway.
const FLUSH_AFTER: Duration = Duration::from_millis(250);
/// How often partitions are created and old ones dropped.
const HOUSEKEEPING_EVERY: Duration = Duration::from_secs(6 * 60 * 60);
/// How long the peers packets are attributed against are reused before they are read again. Every batch
/// would read them several times a second for an answer that changes when an extension or a trunk is
/// added; a capture is a trace and not billing, so a peer created a moment ago going unattributed for
/// this long costs the first line of its own trace and nothing else.
const PEERS_FOR: Duration = Duration::from_secs(30);

/// Start collecting. Returns the tasks so a shutdown can stop them. `registration` is this process, which
/// drops captured traffic past its window only while it leads.
pub async fn collect(
    database: Database,
    address: SocketAddr,
    key: Option<String>,
    retention_days: u16,
    metrics: Arc<Metrics>,
    registration: instances::Registration,
) -> Result<Vec<tokio::task::JoinHandle<()>>, String> {
    // Before the first packet arrives, not six hours later: without this month's partition the
    // first writes would fail and the traffic would be lost.
    if let Err(error) = capture::ensure_partitions(&database, jiff::Timestamp::now()).await {
        tracing::warn!(%error, "capture partitions could not be created");
    }
    let socket = UdpSocket::bind(address)
        .await
        .map_err(|error| format!("cannot listen for HEP on {address}: {error}"))?;
    tracing::info!(
        "capturing SIP and RTCP over HEP on {address}/udp, keeping {retention_days} days"
    );
    let (sender, receiver) = mpsc::channel::<Packet>(QUEUE);
    Ok(vec![
        tokio::spawn(receive(socket, key, sender, Arc::clone(&metrics))),
        tokio::spawn(write(database.clone(), receiver, Arc::clone(&metrics))),
        tokio::spawn(partitions(database.clone())),
        tokio::spawn(retention(database, retention_days, registration)),
    ])
}

async fn receive(
    socket: UdpSocket,
    key: Option<String>,
    sender: mpsc::Sender<Packet>,
    metrics: Arc<Metrics>,
) {
    let mut buffer = vec![0u8; MAX_DATAGRAM];
    let mut refused = 0u64;
    loop {
        let read = match socket.recv_from(&mut buffer).await {
            Ok((read, _from)) => read,
            Err(error) => {
                tracing::error!(%error, "the HEP socket failed");
                return;
            }
        };
        let packet = match hep::parse(&buffer[..read], key.as_deref()) {
            Ok(captured) => Packet::from_hep(captured),
            Err(error) => {
                refused += 1;
                // One line per hundred: a misconfigured sender should be visible without filling
                // the log at the rate it sends.
                if refused % 100 == 1 {
                    tracing::warn!(%error, refused, "a HEP packet was refused");
                }
                metrics.captured(false);
                continue;
            }
        };
        match packet {
            Ok(packet) => {
                metrics.captured(true);
                if sender.try_send(packet).is_err() {
                    metrics.capture_dropped();
                }
            }
            // A keepalive is understood and deliberately not stored, so it never reaches the queue
            // either; counting it apart from a packet that could not be filed is what makes the
            // saving visible.
            Err(NotFiled::Keepalive) => metrics.capture_filtered(),
            Err(NotFiled::NoCall) => metrics.captured(false),
        }
    }
}

/// The peers a batch is attributed against, and when they were read.
struct Peers {
    directory: Directory,
    read_at: Instant,
}

async fn write(database: Database, mut receiver: mpsc::Receiver<Packet>, metrics: Arc<Metrics>) {
    let mut batch: Vec<Packet> = Vec::with_capacity(BATCH);
    let mut peers: Option<Peers> = None;
    loop {
        let deadline = tokio::time::sleep(FLUSH_AFTER);
        tokio::pin!(deadline);
        tokio::select! {
            packet = receiver.recv() => match packet {
                Some(packet) => {
                    batch.push(packet);
                    if batch.len() >= BATCH {
                        flush(&database, &mut batch, &mut peers, &metrics).await;
                    }
                }
                None => {
                    flush(&database, &mut batch, &mut peers, &metrics).await;
                    return;
                }
            },
            () = &mut deadline => flush(&database, &mut batch, &mut peers, &metrics).await,
        }
    }
}

async fn flush(
    database: &Database,
    batch: &mut Vec<Packet>,
    peers: &mut Option<Peers>,
    metrics: &Metrics,
) {
    if batch.is_empty() {
        return;
    }
    attribute(database, batch, peers).await;
    match capture::store(database, batch).await {
        Ok(written) => metrics.capture_stored(written),
        Err(error) => {
            tracing::warn!(%error, packets = batch.len(), "captured packets could not be stored");
            metrics.capture_store_failed();
        }
    }
    batch.clear();
}

/// Work out who each packet of the batch concerns, refreshing the peers first when they are stale.
///
/// A directory that cannot be read leaves the batch unattributed rather than unstored: the packets are
/// still the operator's to read, and the peers whose traffic this was will be attributed again from the
/// next batch. The last directory read is kept meanwhile, since a database that is briefly away has not
/// changed anyone's extensions.
async fn attribute(database: &Database, batch: &mut [Packet], peers: &mut Option<Peers>) {
    let stale = peers
        .as_ref()
        .is_none_or(|peers| peers.read_at.elapsed() >= PEERS_FOR);
    if stale {
        match attribution::directory(database).await {
            Ok(directory) => {
                *peers = Some(Peers {
                    directory,
                    read_at: Instant::now(),
                });
            }
            Err(error) => {
                tracing::warn!(
                    %error,
                    "the peers captured traffic is attributed to could not be read; this batch stays with the operator"
                );
            }
        }
    }
    let Some(peers) = peers.as_ref() else {
        return;
    };
    for packet in batch {
        packet.attribute(&peers.directory);
    }
}

/// Create the coming days' partitions, on every node.
///
/// Not leader-only, deliberately: a node writes into these partitions, so one that had to wait for another
/// node to create them would lose its traffic meanwhile. Creating them is idempotent.
async fn partitions(database: Database) {
    loop {
        match capture::ensure_partitions(&database, jiff::Timestamp::now()).await {
            Ok(partitions) => tracing::debug!(?partitions, "capture partitions are in place"),
            Err(error) => tracing::warn!(%error, "capture partitions could not be created"),
        }
        tokio::time::sleep(HOUSEKEEPING_EVERY).await;
    }
}

/// Drop the captured traffic past its window, as the leader only.
async fn retention(database: Database, retention_days: u16, registration: instances::Registration) {
    loop {
        let turn = match capture::prune(
            &database,
            &registration,
            retention_days,
            jiff::Timestamp::now(),
        )
        .await
        {
            Ok(Some(dropped)) => {
                if !dropped.is_empty() {
                    tracing::info!(?dropped, "dropped captured traffic past its retention");
                }
                leader::Turn::Ran
            }
            Ok(None) => leader::Turn::NotLeader,
            Err(error) => {
                tracing::warn!(%error, "captured traffic could not be pruned");
                leader::Turn::Failed
            }
        };
        tokio::time::sleep(leader::wait_after(turn, HOUSEKEEPING_EVERY)).await;
    }
}
