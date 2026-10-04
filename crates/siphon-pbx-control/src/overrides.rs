//! Writing an override toggle on behalf of a call.
//!
//! The flow engine has no I/O, so a Set override block emits a command and this is what carries it out.
//! A trait rather than the database directly, for the same reason every other per-call service here is
//! one: the actor's tests script it, and the actor never holds a connection pool.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::toggles;
use siphon_pbx_flow::ids::ToggleId;
use siphon_pbx_flow::model::ToggleSetting;

/// What the toggle became, once it has been written.
pub type OverrideFuture<'a> =
    Pin<Box<dyn Future<Output = Result<bool, siphon_pbx_core::Error>> + Send + 'a>>;

/// Puts one of an organisation's override toggles in a state.
pub trait Overrides: Send + Sync + 'static {
    /// Set the toggle, and answer with what it is now.
    ///
    /// What it *is*, not what was asked for: the two differ for [`ToggleSetting::Flip`], and the caller
    /// is told which way the switch went.
    fn set<'a>(
        &'a self,
        tenant: &'a TenantId,
        toggle: &'a ToggleId,
        state: ToggleSetting,
    ) -> OverrideFuture<'a>;
}

/// Writes the toggle in the organisation's own storage.
#[derive(Clone)]
pub struct DatabaseOverrides {
    database: Database,
}

impl DatabaseOverrides {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl Overrides for DatabaseOverrides {
    fn set<'a>(
        &'a self,
        tenant: &'a TenantId,
        toggle: &'a ToggleId,
        state: ToggleSetting,
    ) -> OverrideFuture<'a> {
        Box::pin(async move {
            let mut connection = self.database.get().await?;
            // One transaction for the read and the write, and that is the whole reason this is not two
            // calls from the actor. A flip is read-modify-write: without the transaction two calls
            // dialling the same code in the same instant could both read `off` and both write `on`, and
            // one of the two people would be told the switch moved when their own flip did nothing.
            let transaction = connection.transaction().await?;
            let wanted = match state {
                ToggleSetting::On => true,
                ToggleSetting::Off => false,
                ToggleSetting::Flip => {
                    // `FOR UPDATE` is what makes the pair atomic rather than merely wrapped: it holds
                    // the row against another transaction's read until this one commits.
                    !toggles::locked_state(&transaction, tenant, toggle).await?
                }
            };
            let set = toggles::set(&transaction, tenant, toggle, wanted).await?;
            transaction.commit().await?;
            Ok(set.on)
        })
    }
}
