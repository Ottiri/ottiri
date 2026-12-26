//! Typed counterpart client; never carries a GUI confirmation command or private seed.
use ottiri_protocol::ring::companion::{CompanionRequest, CompanionResponse};
use std::path::{Path, PathBuf};
#[derive(Clone)]
pub struct CompanionClient {
    endpoint: PathBuf,
    daemon_store: PathBuf,
}
impl CompanionClient {
    pub fn for_store(store: &Path) -> Result<Self, String> {
        {
            let daemon_store =
                ottiri_core::local_ipc::canonical_store(store).map_err(|e| e.to_string())?;
            let endpoint = ottiri_core::local_ipc::companion_endpoint(&daemon_store)
                .map_err(|e| e.to_string())?;
            Ok(Self {
                endpoint,
                daemon_store,
            })
        }
    }
    /// A retained, already validated counterpart profile names both the endpoint and the
    /// Daemon store.
    pub fn for_profile(profile: &ottiri_protocol::ring::companion::CompanionProfile) -> Self {
        Self {
            endpoint: PathBuf::from(&profile.endpoint),
            daemon_store: PathBuf::from(&profile.daemon_store),
        }
    }
    pub fn daemon_store(&self) -> &Path {
        &self.daemon_store
    }
    pub fn endpoint(&self) -> &Path {
        &self.endpoint
    }
    pub fn request_until(
        &self,
        request: CompanionRequest,
        until: std::time::Instant,
        cancel: std::sync::Arc<std::sync::atomic::AtomicBool>,
    ) -> Result<CompanionResponse, String> {
        let budget = ottiri_core::local_ipc::RequestBudget::for_operation(until, cancel);
        let response = ottiri_core::local_ipc::exchange_until(&self.endpoint, &request, &budget)
            .map_err(|_| "protected counterpart readiness unavailable".to_string())?;
        match response {
            CompanionResponse::Error { message } => Err(message),
            response => Ok(response),
        }
    }
    pub fn request(&self, request: CompanionRequest) -> Result<CompanionResponse, String> {
        {
            let response =
                ottiri_core::local_ipc::exchange::<_, CompanionResponse>(&self.endpoint, &request)
                    .map_err(|e| format!("protected counterpart unavailable: {e}"))?;
            match response {
                CompanionResponse::Error { message } => Err(message),
                response => Ok(response),
            }
        }
    }
}
