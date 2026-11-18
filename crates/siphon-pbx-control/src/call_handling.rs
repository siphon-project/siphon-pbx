//! Changing how the calling phone's extension is handled, on behalf of a call.
//!
//! The flow engine has no I/O, so a Set call handling block emits a command and this is what carries it
//! out. A trait rather than the database directly, for the reason [`crate::overrides`] is one: the actor's
//! tests script it, and the actor never holds a connection pool.

use std::future::Future;
use std::pin::Pin;

use siphon_pbx_core::TenantId;
use siphon_pbx_core::db::Database;
use siphon_pbx_core::extensions;
use siphon_pbx_flow::ids::ExtensionId;
use siphon_pbx_flow::model::CallHandlingChange;

/// What is now the case, in words, once the change has been made.
pub type CallHandlingFuture<'a> =
    Pin<Box<dyn Future<Output = Result<String, siphon_pbx_core::Error>> + Send + 'a>>;

/// Changes how an extension of an organisation handles its calls.
pub trait CallHandling: Send + Sync + 'static {
    /// Make `change` to `extension`, and answer with what is now the case.
    ///
    /// The extension is the one the call came from and is never chosen by the flow: the actor passes the
    /// one its own registration check named, which is what keeps a feature code to the dialling phone's own
    /// settings.
    fn change<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a ExtensionId,
        change: &'a CallHandlingChange,
    ) -> CallHandlingFuture<'a>;
}

/// Writes the change in the organisation's own storage.
#[derive(Clone)]
pub struct DatabaseCallHandling {
    database: Database,
}

impl DatabaseCallHandling {
    pub fn new(database: Database) -> Self {
        Self { database }
    }
}

impl CallHandling for DatabaseCallHandling {
    fn change<'a>(
        &'a self,
        tenant: &'a TenantId,
        extension: &'a ExtensionId,
        change: &'a CallHandlingChange,
    ) -> CallHandlingFuture<'a> {
        Box::pin(async move {
            extensions::change_handling_from_the_phone(&self.database, tenant, extension, change)
                .await
        })
    }
}
