//! Trait shared across all methods for connecting to the YubiHSM2

use crate::connector;
use uuid::Uuid;

/// Connections to the HSM
pub trait Connection: Send + Sync {
    /// Take the most recent HTTP response, if this is an HTTP connection.
    #[cfg(feature = "http")]
    fn take_http_response(&self) -> Option<super::http::HttpResponse> {
        None
    }

    /// Send a command message to the HSM, then read and return the response
    fn send_message(
        &self,
        uuid: Uuid,
        msg: connector::Message,
    ) -> Result<connector::Message, connector::Error>;
}
