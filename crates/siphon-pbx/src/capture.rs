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
use std::time::Duration;

use siphon_pbx_api::Metrics;
use siphon_pbx_core::capture::{self, Packet, hep};
use siphon_pbx_core::db::Database;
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

/// Start collecting. Returns the tasks so a shutdown can stop them.
pub async fn collect(
    database: Database,
    address: SocketAddr,
    key: Option<String>,
    retention_days: u16,
    metrics: Arc<Metrics>,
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
        tokio::spawn(housekeeping(database, retention_days)),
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
            Some(packet) => {
                metrics.captured(true);
                if sender.try_send(packet).is_err() {
                    metrics.capture_dropped();
                }
            }
            None => metrics.captured(false),
        }
    }
}

async fn write(database: Database, mut receiver: mpsc::Receiver<Packet>, metrics: Arc<Metrics>) {
    let mut batch: Vec<Packet> = Vec::with_capacity(BATCH);
    loop {
        let deadline = tokio::time::sleep(FLUSH_AFTER);
        tokio::pin!(deadline);
        tokio::select! {
            packet = receiver.recv() => match packet {
                Some(packet) => {
                    batch.push(packet);
                    if batch.len() >= BATCH {
                        flush(&database, &mut batch, &metrics).await;
                    }
                }
                None => {
                    flush(&database, &mut batch, &metrics).await;
                    return;
                }
            },
            () = &mut deadline => flush(&database, &mut batch, &metrics).await,
        }
    }
}

async fn flush(database: &Database, batch: &mut Vec<Packet>, metrics: &Metrics) {
    if batch.is_empty() {
        return;
    }
    match capture::store(database, batch).await {
        Ok(written) => metrics.capture_stored(written),
        Err(error) => {
            tracing::warn!(%error, packets = batch.len(), "captured packets could not be stored");
            metrics.capture_store_failed();
        }
    }
    batch.clear();
}

async fn housekeeping(database: Database, retention_days: u16) {
    loop {
        let now = jiff::Timestamp::now();
        match capture::ensure_partitions(&database, now).await {
            Ok(partitions) => tracing::debug!(?partitions, "capture partitions are in place"),
            Err(error) => tracing::warn!(%error, "capture partitions could not be created"),
        }
        match capture::prune(&database, retention_days, now).await {
            Ok(dropped) if !dropped.is_empty() => {
                tracing::info!(?dropped, "dropped captured traffic past its retention");
            }
            Ok(_) => {}
            Err(error) => tracing::warn!(%error, "captured traffic could not be pruned"),
        }
        tokio::time::sleep(HOUSEKEEPING_EVERY).await;
    }
}
