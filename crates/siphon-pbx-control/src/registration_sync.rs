//! Registration state from siphon-sip's control plane: which phones are registered on this node, and
//! whether this node's outbound registrations to the carriers are up.
//!
//! The control app subscribes to two event classes, `registration` (`RegistrationChanged`, the bindings
//! siphon-sip's registrar holds) and `outbound_registration` (`RegistrantChanged`, the REGISTERs it sends
//! upstream). siphon-sip numbers every event of a class with a per-process `seq` that rises by one per
//! event, and stamps the process's boot `instance_epoch`, new at every start. Two verbs,
//! `registrations` and `outbound_registrations`, answer with everything held now and the `seq` it is
//! current to (each reads its number before the state, and each event takes its number before reading
//! the state it reports).
//!
//! That pair is what keeps this node's copy whole, by the rule siphon-sip documents:
//!
//! * read the whole state on connecting, and replace this node's copy with it;
//! * apply an event only when it is the next one after what is held ([`Order`]): one numbered at or
//!   below it is already reflected, and is left out rather than overwriting something newer;
//! * a number that skips, or an epoch that changed, means events were lost (a queue that dropped its
//!   oldest, siphon-sip's own event task falling behind, a siphon-sip restart): read the whole state
//!   again, and apply only what is newer than it.
//!
//! Every write is this node's own ([`siphon_pbx_core::registrations`] keys each row by the node), so two
//! nodes on one database never overwrite each other. A `snapshot` event, which siphon-sip re-delivers
//! every AoR under after its event task fell behind, is applied like any other change: it is the AoR's
//! whole current state, numbered like everything else.
//!
//! The connection the events arrive on is driven by the control client, which reconnects on its own and
//! says so ([`Update::Reconnected`], from its reconnect handler, before any event of the new connection):
//! events pushed while it was away are not replayed, so the whole state is read again at once. The same
//! read also happens every [`READ_AGAIN_EVERY`], a backstop for a loss nothing else showed.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use siphon_control_client::proto::ControlErrorCode;
use siphon_control_client::proto::sip::{
    OutboundRegistration, OutboundRegistrationsReply, RegistrantChangedPayload,
    RegistrationChangedPayload, RegistrationContact, RegistrationsReply,
};
use siphon_control_client::{AppEvent, ControlError, SipClient};
use siphon_pbx_core::db::Database;
use siphon_pbx_core::instances::NodeId;
use siphon_pbx_core::registrations::{self, AorBindings, Binding, TrunkReport, TrunkState};
use tokio::sync::mpsc;

/// How often the whole state is read again although nothing said it must be. A backstop for an event
/// lost with nothing to show the gap; a reconnect and every skipped number are already caught.
pub const READ_AGAIN_EVERY: Duration = Duration::from_secs(300);

/// A future the rail or the store answers with.
pub type Answer<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Where this node's registration state comes from: its siphon-sip's control plane.
pub trait RegistrationRail: Send + Sync {
    /// Every binding the registrar holds now, and the `seq` it is current to.
    fn registrations(&self) -> Answer<'_, Result<RegistrationsReply, ControlError>>;

    /// Every outbound registration's state now, and its `seq`. `None` when siphon-sip sends none at all
    /// (it answers `unavailable` without a `registrant:` block).
    fn outbound_registrations(
        &self,
    ) -> Answer<'_, Result<Option<OutboundRegistrationsReply>, ControlError>>;
}

impl RegistrationRail for SipClient {
    fn registrations(&self) -> Answer<'_, Result<RegistrationsReply, ControlError>> {
        Box::pin(SipClient::registrations(self))
    }

    fn outbound_registrations(
        &self,
    ) -> Answer<'_, Result<Option<OutboundRegistrationsReply>, ControlError>> {
        Box::pin(async move {
            match SipClient::outbound_registrations(self).await {
                Ok(reply) => Ok(Some(reply)),
                Err(error) if error.code() == Some(ControlErrorCode::Unavailable) => Ok(None),
                Err(error) => Err(error),
            }
        })
    }
}

/// Where this node's registration state is kept.
pub trait RegistrationStore: Send + Sync {
    /// Replace every binding this node holds with `registrations`.
    fn replace_extensions<'a>(
        &'a self,
        registrations: &'a [AorBindings],
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>>;

    /// Replace this node's bindings of one AoR.
    fn record_extension<'a>(
        &'a self,
        bindings: &'a AorBindings,
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>>;

    /// Replace every trunk state this node holds with `reports`.
    fn replace_trunks<'a>(
        &'a self,
        reports: &'a [TrunkReport],
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>>;

    /// Replace this node's state of one trunk.
    fn record_trunk<'a>(
        &'a self,
        report: &'a TrunkReport,
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>>;
}

/// The database, as one node writes it.
#[derive(Clone)]
pub struct DatabaseRegistrations {
    database: Database,
    node: NodeId,
}

impl DatabaseRegistrations {
    pub fn new(database: Database, node: NodeId) -> Self {
        Self { database, node }
    }
}

impl RegistrationStore for DatabaseRegistrations {
    fn replace_extensions<'a>(
        &'a self,
        registrations: &'a [AorBindings],
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
        Box::pin(registrations::replace_extensions(
            &self.database,
            &self.node,
            registrations,
        ))
    }

    fn record_extension<'a>(
        &'a self,
        bindings: &'a AorBindings,
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
        Box::pin(registrations::record_extension(
            &self.database,
            &self.node,
            bindings,
        ))
    }

    fn replace_trunks<'a>(
        &'a self,
        reports: &'a [TrunkReport],
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
        Box::pin(registrations::replace_trunks(
            &self.database,
            &self.node,
            reports,
        ))
    }

    fn record_trunk<'a>(
        &'a self,
        report: &'a TrunkReport,
    ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
        Box::pin(registrations::record_trunk(
            &self.database,
            &self.node,
            report,
        ))
    }
}

/// What to do with one numbered event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// It is the next one: apply it.
    Apply,
    /// What is held already reflects it: leave it out.
    Stale,
    /// Something was lost before it, or nothing has been read yet: read the whole state first.
    ReadAgain,
}

/// Where one class of events stands: the siphon-sip process (`instance_epoch`) and the last `seq`
/// reflected in what is held. Empty until the whole state has been read.
#[derive(Debug, Default, Clone, PartialEq, Eq)]
pub struct Order {
    held: Option<(Option<String>, u64)>,
}

impl Order {
    /// The whole state was read: it is current to `seq` of the process `epoch`.
    pub fn read(&mut self, epoch: Option<String>, seq: u64) {
        self.held = Some((epoch, seq));
    }

    /// What is held can no longer be trusted to follow on from anything: the next event reads the
    /// whole state again.
    pub fn forget(&mut self) {
        self.held = None;
    }

    /// Whether an event numbered `seq` by the process `epoch` follows on from what is held, and moves
    /// the order past it when it does.
    ///
    /// An event with no number cannot be placed at all, so it is answered with a read of the whole
    /// state, which is always right: siphon-sip numbers every one from 1.15.1, which this release pins.
    pub fn admit(&mut self, epoch: Option<&str>, seq: Option<u64>) -> Admission {
        let Some((held_epoch, held_seq)) = &mut self.held else {
            return Admission::ReadAgain;
        };
        let Some(seq) = seq else {
            return Admission::ReadAgain;
        };
        // A new process numbers from the start again, so its numbers say nothing against the old one's.
        if held_epoch.as_deref() != epoch {
            return Admission::ReadAgain;
        }
        if seq <= *held_seq {
            return Admission::Stale;
        }
        if seq == *held_seq + 1 {
            *held_seq = seq;
            return Admission::Apply;
        }
        Admission::ReadAgain
    }
}

/// One change siphon-sip reported.
#[derive(Debug, Clone, PartialEq)]
pub enum Change {
    /// A phone's bindings (`RegistrationChanged`).
    Phone(RegistrationChangedPayload),
    /// An outbound registration (`RegistrantChanged`).
    Trunk(RegistrantChangedPayload),
}

impl Change {
    /// The change an application-level event reports, when it is a registration event this follows.
    pub fn of(event: &AppEvent) -> Option<Self> {
        event
            .registration()
            .map(Self::Phone)
            .or_else(|| event.registrant().map(Self::Trunk))
    }
}

/// What the task that follows a node's registrations is told, in the order it happened.
#[derive(Debug, Clone, PartialEq)]
pub enum Update {
    /// One change siphon-sip reported.
    Change(Change),
    /// The control client lost its connection and has it again. Events pushed while it was away are not
    /// replayed, so the whole state is read again at once.
    Reconnected,
}

/// One node's registration state, kept in step with its siphon-sip.
pub struct RegistrationSync {
    rail: Arc<dyn RegistrationRail>,
    store: Arc<dyn RegistrationStore>,
    phones: Order,
    trunks: Order,
}

impl RegistrationSync {
    pub fn new(rail: Arc<dyn RegistrationRail>, store: Arc<dyn RegistrationStore>) -> Self {
        Self {
            rail,
            store,
            phones: Order::default(),
            trunks: Order::default(),
        }
    }

    /// Read both classes' whole state, and replace this node's copy with it.
    pub async fn read_all(&mut self) {
        self.read_phones().await;
        self.read_trunks().await;
    }

    /// Apply one reported change, reading the whole state first when it does not follow on from what is
    /// held.
    pub async fn apply(&mut self, change: Change) {
        match change {
            Change::Phone(payload) => self.apply_phone(payload).await,
            Change::Trunk(payload) => self.apply_trunk(payload).await,
        }
    }

    async fn apply_phone(&mut self, payload: RegistrationChangedPayload) {
        let epoch = payload.instance_epoch.as_deref();
        let mut admission = self.phones.admit(epoch, payload.seq);
        if admission == Admission::ReadAgain {
            tracing::info!(
                seq = ?payload.seq,
                epoch = ?payload.instance_epoch,
                "a registration change does not follow on from what is held; reading every registration again"
            );
            if !self.read_phones().await {
                return;
            }
            admission = self.phones.admit(epoch, payload.seq);
        }
        match admission {
            Admission::Apply => {
                let bindings = aor_bindings(&payload.aor, &payload.contacts);
                tracing::debug!(
                    aor = %payload.aor,
                    event = %payload.event,
                    contacts = bindings.bindings.len(),
                    seq = ?payload.seq,
                    "registration"
                );
                if let Err(error) = self.store.record_extension(&bindings).await {
                    tracing::error!(%error, aor = %payload.aor, event = %payload.event, "storing a registration failed; every registration is read again at the next change");
                    self.phones.forget();
                }
            }
            Admission::Stale => {
                tracing::debug!(aor = %payload.aor, seq = ?payload.seq, "a registration change already reflected in what is held was left out");
            }
            Admission::ReadAgain => {
                // A whole state read just now is current to past this event (it was numbered before the
                // read), so this cannot happen unless siphon-sip broke its own rule. What is held is that
                // read, which is the authority, so the event is left out rather than applied blind.
                tracing::error!(aor = %payload.aor, seq = ?payload.seq, epoch = ?payload.instance_epoch, "a registration change still does not follow on from the state read for it; leaving it out");
                self.phones.forget();
            }
        }
    }

    async fn apply_trunk(&mut self, payload: RegistrantChangedPayload) {
        let epoch = payload.instance_epoch.as_deref();
        let mut admission = self.trunks.admit(epoch, payload.seq);
        if admission == Admission::ReadAgain {
            tracing::info!(
                seq = ?payload.seq,
                epoch = ?payload.instance_epoch,
                "an outbound registration change does not follow on from what is held; reading every outbound registration again"
            );
            if !self.read_trunks().await {
                return;
            }
            admission = self.trunks.admit(epoch, payload.seq);
        }
        let aor = payload.registration.aor.clone();
        match admission {
            Admission::Apply => {
                let report = trunk_report(&payload.registration, Some(&payload.event));
                tracing::debug!(%aor, event = %payload.event, state = ?report.state, seq = ?payload.seq, "outbound registration");
                if let Err(error) = self.store.record_trunk(&report).await {
                    tracing::error!(%error, %aor, event = %payload.event, "storing an outbound registration failed; every outbound registration is read again at the next change");
                    self.trunks.forget();
                }
            }
            Admission::Stale => {
                tracing::debug!(%aor, seq = ?payload.seq, "an outbound registration change already reflected in what is held was left out");
            }
            Admission::ReadAgain => {
                tracing::error!(%aor, seq = ?payload.seq, epoch = ?payload.instance_epoch, "an outbound registration change still does not follow on from the state read for it; leaving it out");
                self.trunks.forget();
            }
        }
    }

    /// Read every binding and replace this node's with them. Whether that worked: when it did not,
    /// nothing is held to order against, so the next change reads again.
    async fn read_phones(&mut self) -> bool {
        let reply = match self.rail.registrations().await {
            Ok(reply) => reply,
            Err(error) => {
                tracing::warn!(%error, "siphon-sip's registrations could not be read; they are read again at the next change");
                self.phones.forget();
                return false;
            }
        };
        let registrations: Vec<AorBindings> = reply
            .registrations
            .iter()
            .map(|registration| aor_bindings(&registration.aor, &registration.contacts))
            .collect();
        if let Err(error) = self.store.replace_extensions(&registrations).await {
            tracing::error!(%error, "storing siphon-sip's registrations failed; they are read again at the next change");
            self.phones.forget();
            return false;
        }
        tracing::info!(
            registered = registrations.len(),
            seq = reply.seq,
            epoch = ?reply.instance_epoch,
            "read every registration siphon-sip holds"
        );
        self.phones.read(reply.instance_epoch, reply.seq);
        true
    }

    /// Read every outbound registration and replace this node's trunk states with them, as
    /// [`Self::read_phones`] does.
    async fn read_trunks(&mut self) -> bool {
        let reply = match self.rail.outbound_registrations().await {
            Ok(reply) => reply,
            Err(error) => {
                tracing::warn!(%error, "siphon-sip's outbound registrations could not be read; they are read again at the next change");
                self.trunks.forget();
                return false;
            }
        };
        let Some(reply) = reply else {
            // Nothing is registered upstream, so this node has no trunk state; and no event of the class
            // can come, so there is nothing to order.
            if let Err(error) = self.store.replace_trunks(&[]).await {
                tracing::error!(%error, "clearing this node's trunk states failed");
            }
            self.trunks.forget();
            return false;
        };
        let reports: Vec<TrunkReport> = reply
            .registrations
            .iter()
            .map(|registration| trunk_report(registration, None))
            .collect();
        if let Err(error) = self.store.replace_trunks(&reports).await {
            tracing::error!(%error, "storing siphon-sip's outbound registrations failed; they are read again at the next change");
            self.trunks.forget();
            return false;
        }
        tracing::info!(
            registrations = reports.len(),
            seq = reply.seq,
            epoch = ?reply.instance_epoch,
            "read every outbound registration siphon-sip sends"
        );
        self.trunks.read(reply.instance_epoch, reply.seq);
        true
    }
}

/// One AoR's bindings as the store keeps them.
fn aor_bindings(aor: &str, contacts: &[RegistrationContact]) -> AorBindings {
    AorBindings {
        aor: aor.to_owned(),
        bindings: contacts
            .iter()
            .map(|contact| Binding {
                contact: contact.uri.clone(),
                source: contact.received.clone(),
                expires_secs: i64::try_from(contact.expires).unwrap_or(i64::MAX),
                auth_username: contact.auth_username.clone(),
            })
            .collect(),
    }
}

/// One outbound registration as the store keeps it. With an `event`, the state is what that change left
/// it in; a whole-state reply has none, so its state is read from what siphon-sip says it is now.
fn trunk_report(registration: &OutboundRegistration, event: Option<&str>) -> TrunkReport {
    let current = registration.state.as_deref();
    // A state a later siphon-sip added would otherwise read as an attempt in flight and store nothing,
    // leaving the trunk showing whatever it last was. Say so, so the gap is seen rather than inferred.
    if let Some(state) = current.filter(|state| !TrunkState::is_known_state(state)) {
        tracing::warn!(
            aor = registration.aor,
            state,
            "siphon-sip reported an outbound registration state this release does not know; the trunk \
             keeps the state stored before it"
        );
    }
    TrunkReport {
        aor: registration.aor.clone(),
        state: match event {
            Some(event) => TrunkState::from_event(event, current),
            None => current.and_then(TrunkState::from_state),
        },
        expires_secs: i64::try_from(registration.expires_in).unwrap_or(i64::MAX),
        failure_count: i32::try_from(registration.failure_count).unwrap_or(i32::MAX),
        status_code: registration.status_code.map(i32::from),
    }
}

/// Keep this node's registration state in step with its siphon-sip for as long as the connection lasts:
/// the whole state first, then each change in the order it arrives, the whole state again as soon as the
/// control client says it reconnected, and again every [`READ_AGAIN_EVERY`] as a backstop.
///
/// One task, applying one change at a time, so a later change of an AoR can never be written before an
/// earlier one. The changes arrive on their own channel so that following them never waits on anything
/// that takes calls.
pub async fn follow(
    rail: Arc<dyn RegistrationRail>,
    store: Arc<dyn RegistrationStore>,
    mut updates: mpsc::UnboundedReceiver<Update>,
) {
    let mut sync = RegistrationSync::new(rail, store);
    // The first tick is at once: that is the read on connecting.
    let mut again = tokio::time::interval(READ_AGAIN_EVERY);
    again.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        tokio::select! {
            _ = again.tick() => sync.read_all().await,
            update = updates.recv() => match update {
                Some(Update::Change(change)) => sync.apply(change).await,
                Some(Update::Reconnected) => {
                    tracing::info!("the control connection is back; reading every registration again");
                    sync.read_all().await;
                }
                None => return,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use siphon_control_client::proto::sip::Registration;
    use std::sync::Mutex;

    const EPOCH: &str = "3c1f8a52-6e0d-4b7a-9f21-0d5e8c4b7a10";

    #[test]
    fn nothing_is_applied_before_the_whole_state_is_read() {
        let mut order = Order::default();
        assert_eq!(order.admit(Some(EPOCH), Some(1)), Admission::ReadAgain);
    }

    #[test]
    fn only_the_next_number_is_applied_and_an_older_one_is_left_out() {
        let mut order = Order::default();
        order.read(Some(EPOCH.to_owned()), 10);
        assert_eq!(order.admit(Some(EPOCH), Some(10)), Admission::Stale);
        assert_eq!(order.admit(Some(EPOCH), Some(4)), Admission::Stale);
        assert_eq!(order.admit(Some(EPOCH), Some(11)), Admission::Apply);
        // Applying moved the order: the same number again is now stale, the next one applies.
        assert_eq!(order.admit(Some(EPOCH), Some(11)), Admission::Stale);
        assert_eq!(order.admit(Some(EPOCH), Some(12)), Admission::Apply);
    }

    #[test]
    fn a_skipped_number_reads_everything_again_and_moves_nothing() {
        let mut order = Order::default();
        order.read(Some(EPOCH.to_owned()), 10);
        assert_eq!(order.admit(Some(EPOCH), Some(12)), Admission::ReadAgain);
        // The positive control: the number that was next all along still applies.
        assert_eq!(order.admit(Some(EPOCH), Some(11)), Admission::Apply);
    }

    #[test]
    fn a_new_siphon_sip_process_reads_everything_again_whatever_its_numbers_say() {
        let mut order = Order::default();
        order.read(Some(EPOCH.to_owned()), 10);
        // A restarted process numbers from 1 again: by number alone 11 would look like the next one.
        assert_eq!(
            order.admit(Some("9a2b7c40-0000-4000-8000-000000000001"), Some(11)),
            Admission::ReadAgain
        );
        assert_eq!(order.admit(None, Some(11)), Admission::ReadAgain);
        assert_eq!(order.admit(Some(EPOCH), Some(11)), Admission::Apply);
    }

    #[test]
    fn an_unnumbered_event_reads_everything_again_and_a_forgotten_order_does_too() {
        let mut order = Order::default();
        order.read(Some(EPOCH.to_owned()), 10);
        assert_eq!(order.admit(Some(EPOCH), None), Admission::ReadAgain);
        order.forget();
        assert_eq!(order.admit(Some(EPOCH), Some(11)), Admission::ReadAgain);
    }

    fn contact(uri: &str, received: &str) -> RegistrationContact {
        serde_json::from_value(serde_json::json!({
            "uri": uri, "expires": 600, "q": 1.0, "received": received,
        }))
        .expect("a contact")
    }

    fn registrations(seq: u64, aors: &[(&str, &str)]) -> RegistrationsReply {
        RegistrationsReply {
            seq,
            instance_epoch: Some(EPOCH.to_owned()),
            registrations: aors
                .iter()
                .map(|(aor, received)| Registration {
                    aor: (*aor).to_owned(),
                    contacts: vec![contact(&format!("{aor};ob"), received)],
                })
                .collect(),
            next: None,
        }
    }

    fn changed(seq: u64, aor: &str, contacts: Vec<RegistrationContact>) -> Change {
        Change::Phone(RegistrationChangedPayload {
            seq: Some(seq),
            instance_epoch: Some(EPOCH.to_owned()),
            aor: aor.to_owned(),
            event: if contacts.is_empty() {
                "deregistered".to_owned()
            } else {
                "registered".to_owned()
            },
            contacts,
        })
    }

    /// A rail that answers each read with the next canned reply, and counts the reads.
    #[derive(Default)]
    struct FakeRail {
        phones: Mutex<Vec<RegistrationsReply>>,
        trunks: Mutex<Vec<Option<OutboundRegistrationsReply>>>,
        phone_reads: Mutex<usize>,
    }

    impl RegistrationRail for FakeRail {
        fn registrations(&self) -> Answer<'_, Result<RegistrationsReply, ControlError>> {
            Box::pin(async move {
                *self.phone_reads.lock().expect("reads") += 1;
                let mut replies = self.phones.lock().expect("replies");
                if replies.is_empty() {
                    return Err(ControlError::Closed);
                }
                Ok(replies.remove(0))
            })
        }

        fn outbound_registrations(
            &self,
        ) -> Answer<'_, Result<Option<OutboundRegistrationsReply>, ControlError>> {
            Box::pin(async move {
                let mut replies = self.trunks.lock().expect("replies");
                if replies.is_empty() {
                    return Ok(None);
                }
                Ok(replies.remove(0))
            })
        }
    }

    /// A store that keeps what it was told, by AoR.
    #[derive(Default)]
    struct FakeStore {
        phones: Mutex<std::collections::BTreeMap<String, Vec<Binding>>>,
        trunks: Mutex<std::collections::BTreeMap<String, Option<TrunkState>>>,
    }

    impl FakeStore {
        fn sources(&self, aor: &str) -> Vec<Option<String>> {
            self.phones
                .lock()
                .expect("phones")
                .get(aor)
                .map(|bindings| {
                    bindings
                        .iter()
                        .map(|binding| binding.source.clone())
                        .collect()
                })
                .unwrap_or_default()
        }
    }

    impl RegistrationStore for FakeStore {
        fn replace_extensions<'a>(
            &'a self,
            registrations: &'a [AorBindings],
        ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
            Box::pin(async move {
                let mut phones = self.phones.lock().expect("phones");
                phones.clear();
                for registration in registrations {
                    phones.insert(registration.aor.clone(), registration.bindings.clone());
                }
                Ok(())
            })
        }

        fn record_extension<'a>(
            &'a self,
            bindings: &'a AorBindings,
        ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
            Box::pin(async move {
                let mut phones = self.phones.lock().expect("phones");
                if bindings.bindings.is_empty() {
                    phones.remove(&bindings.aor);
                } else {
                    phones.insert(bindings.aor.clone(), bindings.bindings.clone());
                }
                Ok(())
            })
        }

        fn replace_trunks<'a>(
            &'a self,
            reports: &'a [TrunkReport],
        ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
            Box::pin(async move {
                let mut trunks = self.trunks.lock().expect("trunks");
                trunks.clear();
                for report in reports {
                    trunks.insert(report.aor.clone(), report.state);
                }
                Ok(())
            })
        }

        fn record_trunk<'a>(
            &'a self,
            report: &'a TrunkReport,
        ) -> Answer<'a, Result<(), siphon_pbx_core::Error>> {
            Box::pin(async move {
                self.trunks
                    .lock()
                    .expect("trunks")
                    .insert(report.aor.clone(), report.state);
                Ok(())
            })
        }
    }

    const PHONE: &str = "sip:201@office.test:5061";
    const FIRST: &str = "sip:192.0.2.20:40001;transport=tls";
    const SECOND: &str = "sip:192.0.2.20:40002;transport=tls";

    fn sync(rail: &Arc<FakeRail>, store: &Arc<FakeStore>) -> RegistrationSync {
        RegistrationSync::new(
            Arc::clone(rail) as Arc<dyn RegistrationRail>,
            Arc::clone(store) as Arc<dyn RegistrationStore>,
        )
    }

    #[tokio::test]
    async fn the_whole_state_replaces_what_was_held_and_the_next_change_applies() {
        let rail = Arc::new(FakeRail::default());
        rail.phones
            .lock()
            .expect("replies")
            .push(registrations(7, &[(PHONE, FIRST)]));
        let store = Arc::new(FakeStore::default());
        store.phones.lock().expect("phones").insert(
            "sip:299@office.test".to_owned(),
            vec![Binding {
                contact: "sip:299@192.0.2.99".to_owned(),
                source: None,
                expires_secs: 60,
                auth_username: None,
            }],
        );
        let mut sync = sync(&rail, &store);
        sync.read_all().await;
        assert_eq!(store.sources(PHONE), vec![Some(FIRST.to_owned())]);
        assert!(
            store.sources("sip:299@office.test").is_empty(),
            "an AoR the registrar no longer lists has no binding"
        );
        sync.apply(changed(8, PHONE, vec![contact(PHONE, SECOND)]))
            .await;
        assert_eq!(store.sources(PHONE), vec![Some(SECOND.to_owned())]);
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 1);
    }

    #[tokio::test]
    async fn a_browsers_websocket_binding_is_kept_as_the_registrar_recorded_it() {
        // A browser binds a contact on a name that resolves nowhere (`.invalid`) and reaches the registrar
        // over WebSocket, so the transport parameter on both the contact and its source names it. Nothing
        // here reads the transport: the binding is stored verbatim beside a TLS phone's, and both stay.
        const BROWSER_CONTACT: &str = "sip:k3j2h1g0@z9y8x7.invalid;transport=ws";
        const BROWSER_SOURCE: &str = "sip:192.0.2.30:51000;transport=ws";
        let rail = Arc::new(FakeRail::default());
        rail.phones.lock().expect("replies").push(registrations(
            3,
            &[(PHONE, FIRST), ("sip:202@office.test:5061", BROWSER_SOURCE)],
        ));
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        sync.read_all().await;
        assert_eq!(store.sources(PHONE), vec![Some(FIRST.to_owned())]);
        assert_eq!(
            store.sources("sip:202@office.test:5061"),
            vec![Some(BROWSER_SOURCE.to_owned())]
        );
        sync.apply(changed(
            4,
            "sip:202@office.test:5061",
            vec![contact(BROWSER_CONTACT, BROWSER_SOURCE)],
        ))
        .await;
        assert_eq!(
            store.sources("sip:202@office.test:5061"),
            vec![Some(BROWSER_SOURCE.to_owned())]
        );
        assert_eq!(store.sources(PHONE), vec![Some(FIRST.to_owned())]);
    }

    #[tokio::test]
    async fn a_change_that_lands_after_a_newer_one_does_not_overwrite_it() {
        let rail = Arc::new(FakeRail::default());
        rail.phones
            .lock()
            .expect("replies")
            .push(registrations(7, &[(PHONE, FIRST)]));
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        sync.read_all().await;
        // 8 registers the phone on its second connection; 7, the deregister the whole state already
        // reflected, arrives after it.
        sync.apply(changed(8, PHONE, vec![contact(PHONE, SECOND)]))
            .await;
        sync.apply(changed(7, PHONE, Vec::new())).await;
        assert_eq!(store.sources(PHONE), vec![Some(SECOND.to_owned())]);
        // The positive control: a deregister that IS newer takes it offline.
        sync.apply(changed(9, PHONE, Vec::new())).await;
        assert!(store.sources(PHONE).is_empty());
    }

    #[tokio::test]
    async fn a_lost_change_reads_everything_again_and_the_change_is_applied_only_if_newer() {
        let rail = Arc::new(FakeRail::default());
        {
            let mut replies = rail.phones.lock().expect("replies");
            replies.push(registrations(7, &[(PHONE, FIRST)]));
            // The read the gap causes: current to 12, which already holds the phone on SECOND.
            replies.push(registrations(12, &[(PHONE, SECOND)]));
        }
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        sync.read_all().await;
        // 8 to 10 were lost; 11 says the phone deregistered, but the read shows it registered since.
        sync.apply(changed(11, PHONE, Vec::new())).await;
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 2);
        assert_eq!(store.sources(PHONE), vec![Some(SECOND.to_owned())]);
        // And the order is the read's: 13 follows on from it.
        sync.apply(changed(13, PHONE, Vec::new())).await;
        assert!(store.sources(PHONE).is_empty());
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 2);
    }

    #[tokio::test]
    async fn a_read_that_fails_holds_nothing_to_order_against_so_the_next_change_reads_again() {
        let rail = Arc::new(FakeRail::default());
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        sync.read_all().await; // no reply canned: the read fails
        sync.apply(changed(1, PHONE, vec![contact(PHONE, FIRST)]))
            .await;
        assert!(store.sources(PHONE).is_empty(), "nothing is applied blind");
        rail.phones
            .lock()
            .expect("replies")
            .push(registrations(1, &[(PHONE, FIRST)]));
        sync.apply(changed(2, PHONE, vec![contact(PHONE, SECOND)]))
            .await;
        assert_eq!(store.sources(PHONE), vec![Some(SECOND.to_owned())]);
    }

    /// Runs [`follow`] on a paused clock and lets everything that can run, run, without reaching the
    /// next read-again tick.
    async fn settle() {
        tokio::time::sleep(Duration::from_secs(1)).await;
    }

    #[tokio::test(start_paused = true)]
    async fn a_reconnect_reads_every_registration_again_before_the_timer() {
        let rail = Arc::new(FakeRail::default());
        rail.phones.lock().expect("replies").extend([
            registrations(10, &[("sip:101@example.test", "203.0.113.5:5060")]),
            registrations(
                3,
                &[
                    ("sip:101@example.test", "203.0.113.5:5060"),
                    ("sip:203@example.test", "203.0.113.9:5060"),
                ],
            ),
        ]);
        let store = Arc::new(FakeStore::default());
        let (sender, receiver) = mpsc::unbounded_channel();
        let following = tokio::spawn(follow(
            Arc::clone(&rail) as Arc<dyn RegistrationRail>,
            Arc::clone(&store) as Arc<dyn RegistrationStore>,
            receiver,
        ));
        settle().await;
        // Positive control for the next read: connecting read once, and nothing else has yet.
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 1);
        assert!(store.sources("sip:203@example.test").is_empty());

        // The negative control: well short of the timer, with no reconnect, nothing is read.
        tokio::time::sleep(READ_AGAIN_EVERY / 2).await;
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 1);

        sender.send(Update::Reconnected).expect("the task runs");
        settle().await;
        assert_eq!(*rail.phone_reads.lock().expect("reads"), 2);
        assert_eq!(
            store.sources("sip:203@example.test"),
            vec![Some("203.0.113.9:5060".to_owned())],
            "a phone that registered while the connection was away is stored"
        );
        following.abort();
    }

    fn outbound(seq: u64, state: &str) -> OutboundRegistrationsReply {
        OutboundRegistrationsReply {
            seq,
            instance_epoch: Some(EPOCH.to_owned()),
            registrations: vec![OutboundRegistration {
                aor: "sip:office@carrier.example.test".to_owned(),
                registrar: Some("sip:carrier.example.test".to_owned()),
                state: Some(state.to_owned()),
                expires_in: 1800,
                failure_count: 0,
                status_code: None,
            }],
            next: None,
        }
    }

    fn registrant(seq: u64, event: &str, state: Option<&str>) -> Change {
        Change::Trunk(RegistrantChangedPayload {
            seq: Some(seq),
            instance_epoch: Some(EPOCH.to_owned()),
            event: event.to_owned(),
            registration: OutboundRegistration {
                aor: "sip:office@carrier.example.test".to_owned(),
                registrar: Some("sip:carrier.example.test".to_owned()),
                state: state.map(str::to_owned),
                expires_in: 1800,
                failure_count: 0,
                status_code: None,
            },
        })
    }

    #[tokio::test]
    async fn outbound_registrations_are_ordered_on_their_own_numbers() {
        let rail = Arc::new(FakeRail::default());
        rail.phones
            .lock()
            .expect("replies")
            .push(registrations(500, &[]));
        rail.trunks
            .lock()
            .expect("replies")
            .push(Some(outbound(3, "registered")));
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        sync.read_all().await;
        let state = || {
            store
                .trunks
                .lock()
                .expect("trunks")
                .get("sip:office@carrier.example.test")
                .copied()
        };
        assert_eq!(state(), Some(Some(TrunkState::Registered)));
        // 4 follows the trunks' 3, not the phones' 500.
        sync.apply(registrant(4, "failed", Some("failed"))).await;
        assert_eq!(state(), Some(Some(TrunkState::Failed)));
        sync.apply(registrant(3, "registered", Some("registered")))
            .await;
        assert_eq!(state(), Some(Some(TrunkState::Failed)), "3 is older");
        sync.apply(registrant(5, "snapshot", Some("registered")))
            .await;
        assert_eq!(state(), Some(Some(TrunkState::Registered)));
    }

    #[tokio::test]
    async fn a_trunk_that_loses_its_address_stops_reading_as_registered() {
        // siphon-sip 1.15.2's `awaiting_address`, reported both ways it can arrive: as the change an entry
        // makes when it loses its address, and as the state a whole-state read finds it in.
        let rail = Arc::new(FakeRail::default());
        for _ in 0..2 {
            rail.phones
                .lock()
                .expect("replies")
                .push(registrations(500, &[]));
        }
        rail.trunks
            .lock()
            .expect("replies")
            .push(Some(outbound(3, "registered")));
        rail.trunks
            .lock()
            .expect("replies")
            .push(Some(outbound(9, "awaiting_address")));
        let store = Arc::new(FakeStore::default());
        let mut sync = sync(&rail, &store);
        let state = || {
            store
                .trunks
                .lock()
                .expect("trunks")
                .get("sip:office@carrier.example.test")
                .copied()
        };
        sync.read_all().await;
        assert_eq!(state(), Some(Some(TrunkState::Registered)), "the control");
        sync.apply(registrant(4, "awaiting_address", Some("awaiting_address")))
            .await;
        assert_eq!(state(), Some(Some(TrunkState::Deregistered)));
        sync.apply(registrant(5, "registered", Some("registered")))
            .await;
        assert_eq!(state(), Some(Some(TrunkState::Registered)));
        sync.read_all().await;
        assert_eq!(state(), Some(Some(TrunkState::Deregistered)));
    }

    #[test]
    fn a_trunk_report_of_the_whole_state_reads_its_current_state_and_a_change_reads_its_event() {
        let registration = OutboundRegistration {
            aor: "sip:office@carrier.example.test".to_owned(),
            registrar: None,
            state: None,
            expires_in: 0,
            failure_count: 2,
            status_code: Some(403),
        };
        // Removed: the deregister is the change, though the state is already gone.
        assert_eq!(
            trunk_report(&registration, Some("deregistered")).state,
            Some(TrunkState::Deregistered)
        );
        assert_eq!(trunk_report(&registration, None).state, None);
        let report = trunk_report(&registration, Some("failed"));
        assert_eq!((report.failure_count, report.status_code), (2, Some(403)));
    }

    #[test]
    fn a_contact_keeps_the_digest_username_that_registered_it() {
        // The payload as siphon-sip 1.25.0 sends it: `auth_user` is the identity the digest mapped to and
        // `auth_username` the one the device answered with, and a binding of a phone that did not
        // authenticate has neither.
        let device: RegistrationContact = serde_json::from_value(serde_json::json!({
            "uri": "sip:201@10.0.0.5:5060", "expires": 600, "q": 1.0,
            "received": FIRST, "auth_user": "201", "auth_username": "201-k3x9qa",
        }))
        .expect("a device's contact");
        let bindings = aor_bindings(PHONE, &[device, contact("sip:201@10.0.0.6:5060", FIRST)]);
        assert_eq!(
            bindings
                .bindings
                .iter()
                .map(|binding| binding.auth_username.as_deref())
                .collect::<Vec<_>>(),
            [Some("201-k3x9qa"), None]
        );
    }

    #[test]
    fn a_contact_keeps_the_address_the_register_came_from_as_its_source() {
        let bindings = aor_bindings(PHONE, &[contact("sip:201@10.0.0.5:5060", FIRST)]);
        assert_eq!(bindings.aor, PHONE);
        assert_eq!(
            bindings.bindings,
            vec![Binding {
                contact: "sip:201@10.0.0.5:5060".to_owned(),
                source: Some(FIRST.to_owned()),
                expires_secs: 600,
                auth_username: None,
            }]
        );
    }
}
