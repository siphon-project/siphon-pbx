//! A placed call and its trunks' call limits: a trunk at its limit, or whose limits cannot be read, is
//! skipped as one that cannot take the call, and a trunk the call goes out through is held until the call is
//! over, the same one pool of channels a phone's call out and a carrier's call in count against.

use super::*;

impl Run<'_> {
    /// Ask `trunk`'s limits to let this call out through it, holding the trunk's slot when it is limited.
    /// `false` when a limit refuses it now, or the limits cannot be read: a limit is never exceeded on a guess,
    /// so the trunk is skipped and the path says why.
    pub(super) async fn may_go_out_through(&mut self, trunk: &TrunkId) -> bool {
        let services = &self.context.services;
        let owner = siphon_pbx_core::trunk_slots::Owner {
            node: services.live_calls.node(),
            instance: services.live_calls.instance(),
        };
        let admission = crate::trunk_slots::admit(
            &services.trunk_slots,
            owner,
            self.tenant(),
            &siphon_pbx_core::TrunkId::new(trunk.as_str()),
            siphon_pbx_core::trunk_slots::Direction::Out,
            &self.request.call_id,
        )
        .await;
        match admission {
            Ok(crate::trunk_slots::Admission::Through(slot)) => {
                self.trunk_slots.extend(slot);
                true
            }
            Ok(crate::trunk_slots::Admission::Refused(reached)) => {
                tracing::info!(
                    call_id = self.request.call_id,
                    organisation = %self.tenant(),
                    trunk = trunk.as_str(),
                    %reached,
                    "a placed call skips a trunk at its limit"
                );
                self.note(format!("trunk {trunk} is not used: {reached}"));
                false
            }
            Err(error) => {
                tracing::error!(
                    call_id = self.request.call_id,
                    organisation = %self.tenant(),
                    trunk = trunk.as_str(),
                    %error,
                    "the trunk's call limits could not be checked; a placed call skips it"
                );
                self.note(format!(
                    "trunk {trunk} is not used: its call limits could not be checked"
                ));
                false
            }
        }
    }

    /// Give back the slot of every trunk but `keeping`, awaited: the call went out through that one, or
    /// through none when `keeping` is `None`.
    pub(super) async fn release_the_trunks_but(&mut self, keeping: Option<&TrunkId>) {
        let (kept, released): (Vec<_>, Vec<_>) = std::mem::take(&mut self.trunk_slots)
            .into_iter()
            .partition(|held| keeping.is_some_and(|trunk| held.trunk().as_str() == trunk.as_str()));
        self.trunk_slots = kept;
        for held in released {
            held.release().await;
        }
    }
}
