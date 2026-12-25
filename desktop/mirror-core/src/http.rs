use std::time::Duration;

use chrono::{DateTime, Utc};
use reqwest::{Client, Method, Response, StatusCode};
use serde::{de::DeserializeOwned, Deserialize, Serialize};
use url::Url;

use crate::{
    converge_sync_roots, response_binding::restored_remote_response_matches, BaselineEntry,
    DesktopError, RemoteSessionRecord, Result, SyncCycleBudget, SyncRoot, SyncRootKind,
    MAX_DISCOVERY_ROOTS,
};

mod files;
mod locations;
#[path = "http/manifest_budget.rs"]
mod manifest_budget;
mod manifests;
mod sign_in;

use files::FileEnvelope;
pub use files::{RemoteFile, RemoteFileKind, RemoteMoveTransfer, Workspace};
pub use locations::SyncRootPage;
use manifests::sync_root_access_removed_error;
pub use manifests::SyncRootManifest;
pub use sign_in::{LoginOutcome, LogoutOutcome, RemoteSessionRevocationOutcome, ServerValidation};

pub const MAX_SYNC_DOWNLOAD_BYTES: u64 = 2 * 1024 * 1024 * 1024;
const MAX_SYNC_JSON_BYTES: usize = 16 * 1024 * 1024;
const MAX_SYNC_RESPONSE_ITEMS: usize = 10_000;
const MAX_ENVELOPE_JSON_BYTES: usize = 2 * 1024 * 1024;
/// Names this app and its system in the owner's list of signed-in devices.
const USER_AGENT: &str = if cfg!(target_os = "windows") {
    concat!(
        "ShellX-Drive-Desktop/",
        env!("CARGO_PKG_VERSION"),
        " (Windows)"
    )
} else if cfg!(target_os = "macos") {
    concat!(
        "ShellX-Drive-Desktop/",
        env!("CARGO_PKG_VERSION"),
        " (macOS)"
    )
} else {
    concat!(
        "ShellX-Drive-Desktop/",
        env!("CARGO_PKG_VERSION"),
        " (Linux)"
    )
};
/// Bounds a whole small request, and the silence between two reads of any body.
const REQUEST_TIMEOUT: Duration = Duration::from_secs(45);
/// Slowest average rate at which a body may arrive before Drive gives up on it.
const SLOWEST_BODY_BYTES_PER_SECOND: u64 = 16 * 1024;

#[derive(Clone)]
pub struct DriveHttpClient {
    base_url: Url,
    http: Client,
    cycle_budget: Option<SyncCycleBudget>,
}

trait CycleBudgetedRequest {
    async fn send_with_cycle_budget(self, budget: Option<&SyncCycleBudget>) -> Result<Response>;
}

impl CycleBudgetedRequest for reqwest::RequestBuilder {
    async fn send_with_cycle_budget(self, budget: Option<&SyncCycleBudget>) -> Result<Response> {
        if let Some(budget) = budget {
            budget.charge_transport_request()?;
        }
        Ok(self.send().await?)
    }
}

impl DriveHttpClient {
    pub fn new(server_url: &str) -> Result<Self> {
        let base_url = normalize_server_url(server_url)?;
        #[cfg(test)]
        let base_url = on_this_computer(base_url);
        let http = Client::builder()
            .redirect(reqwest::redirect::Policy::none())
            .connect_timeout(Duration::from_secs(10))
            .timeout(REQUEST_TIMEOUT)
            .read_timeout(REQUEST_TIMEOUT)
            .user_agent(USER_AGENT)
            .build()?;
        Ok(Self {
            base_url,
            http,
            cycle_budget: None,
        })
    }

    pub fn with_cycle_budget(mut self, budget: &SyncCycleBudget) -> Self {
        self.cycle_budget = Some(budget.clone());
        self
    }

    pub fn normalized_url(&self) -> &str {
        self.base_url.as_str().trim_end_matches('/')
    }

    async fn decode_success_json<T: DeserializeOwned>(
        &self,
        response: Response,
        label: &str,
    ) -> Result<T> {
        let response = require_success(response).await?;
        self.decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, label)
            .await
    }

    async fn decode_json_limited<T: DeserializeOwned>(
        &self,
        response: Response,
        max_bytes: usize,
        label: &str,
    ) -> Result<T> {
        decode_json_limited_with_budget(
            response,
            max_bytes,
            label,
            self.cycle_budget.as_ref(),
            false,
        )
        .await
    }

    fn request(&self, method: Method, path: &str) -> reqwest::RequestBuilder {
        self.http.request(method, self.url(path))
    }

    fn authorized(
        &self,
        method: Method,
        path: &str,
        bearer_token: &str,
    ) -> reqwest::RequestBuilder {
        self.request(method, path).bearer_auth(bearer_token)
    }

    fn url(&self, path: &str) -> Url {
        self.base_url
            .join(path.trim_start_matches('/'))
            .expect("fixed Drive endpoint is a valid relative URL")
    }
}

#[path = "http/desktop_agent.rs"]
mod desktop_agent;
pub use desktop_agent::{
    DesktopAgentCommandEventDisposition, DesktopAgentDisconnectTransportError,
    DesktopAgentProgressReport, DesktopAgentTerminalReport,
};

mod uploads;
pub(crate) use uploads::Ending;
pub use uploads::ExistingFileTransfer;

/// Time for one response body. It grows with the size, so a slow connection can
/// finish a large file, and it ends, so a server that trickles bytes forever
/// cannot keep a sync permit.
fn body_time_limit(max_bytes: u64) -> Duration {
    REQUEST_TIMEOUT + Duration::from_secs(max_bytes / SLOWEST_BODY_BYTES_PER_SECOND)
}

fn normalize_server_url(input: &str) -> Result<Url> {
    let mut url = Url::parse(input.trim())
        .map_err(|_| DesktopError::InvalidServerUrl("enter a full server URL".to_string()))?;
    if url.scheme() != "https" || url.host_str().is_none() {
        return Err(DesktopError::InvalidServerUrl(
            "URL must include HTTPS and a host".to_string(),
        ));
    }
    if !url.username().is_empty()
        || url.password().is_some()
        || url.query().is_some()
        || url.fragment().is_some()
    {
        return Err(DesktopError::InvalidServerUrl(
            "URL must not include credentials, a query, or a fragment".to_string(),
        ));
    }
    if !url.path().ends_with('/') {
        let path = format!("{}/", url.path());
        url.set_path(&path);
    }
    Ok(url)
}

/// The small server of a test has no certificate.
#[cfg(test)]
fn on_this_computer(mut url: Url) -> Url {
    if url
        .host_str()
        .is_some_and(|host| host.ends_with("this-computer.test"))
    {
        url.set_scheme("http").unwrap();
        url.set_host(Some("127.0.0.1")).unwrap();
    }
    url
}

/// The one sentence of every Drive version when a workspace is full. The status
/// alone could mean anything, and there is no code for it.
const WORKSPACE_IS_FULL: &str = "validation error: not enough space left in this workspace";

/// How Drive itself refuses a request. Something between the app and Drive may
/// answer with the same status, but not in this form.
#[derive(Default, Deserialize)]
struct Refusal {
    error: String,
    message: String,
}

async fn read_refusal(response: Response) -> (Refusal, DesktopError) {
    let status = response.status();
    let refusal: Result<Refusal> = decode_json_limited(response, 4 * 1024, "refusal").await;
    let refusal = refusal.unwrap_or_default();
    let full = status == StatusCode::BAD_REQUEST && refusal.message == WORKSPACE_IS_FULL;
    let error = if full {
        DesktopError::StorageLimitReached
    } else {
        server_error(status)
    };
    (refusal, error)
}

async fn require_success(response: Response) -> Result<Response> {
    if response.status().is_success() {
        Ok(response)
    } else if response.status() == StatusCode::BAD_REQUEST {
        Err(read_refusal(response).await.1)
    } else {
        Err(server_error(response.status()))
    }
}

async fn decode_json_limited<T: DeserializeOwned>(
    response: Response,
    max_bytes: usize,
    label: &str,
) -> Result<T> {
    decode_json_limited_with_budget(response, max_bytes, label, None, false).await
}

async fn decode_json_limited_with_budget<T: DeserializeOwned>(
    mut response: Response,
    max_bytes: usize,
    label: &str,
    cycle_budget: Option<&SyncCycleBudget>,
    count_files: bool,
) -> Result<T> {
    if response
        .content_length()
        .is_some_and(|length| length > max_bytes as u64)
    {
        return Err(DesktopError::InvalidState(format!(
            "Drive {label} response exceeds its {max_bytes}-byte limit"
        )));
    }
    let mut bytes = Vec::new();
    while let Some(chunk) = response.chunk().await? {
        if let Some(budget) = cycle_budget {
            budget.charge_transport_bytes(chunk.len())?;
        }
        if bytes
            .len()
            .checked_add(chunk.len())
            .is_none_or(|length| length > max_bytes)
        {
            return Err(DesktopError::InvalidState(format!(
                "Drive {label} response exceeds its {max_bytes}-byte limit"
            )));
        }
        bytes.extend_from_slice(&chunk);
    }
    if let Some(budget) = cycle_budget.filter(|_| count_files) {
        let items = manifest_budget::count_manifest_files(&bytes)?;
        if items > MAX_SYNC_RESPONSE_ITEMS {
            return Err(DesktopError::InvalidState(format!(
                "Drive sync root manifest exceeds the {MAX_SYNC_RESPONSE_ITEMS}-item limit"
            )));
        }
        budget.charge_manifest_items(items)?;
    }
    serde_json::from_slice(&bytes).map_err(DesktopError::from)
}

fn server_error(status: StatusCode) -> DesktopError {
    let message = match status {
        StatusCode::UNAUTHORIZED => "sign-in was not accepted",
        StatusCode::FORBIDDEN => "the account cannot access this Drive location",
        StatusCode::NOT_FOUND => "the Drive endpoint was not found",
        StatusCode::CONFLICT => "Drive changed this item before the update could be applied",
        StatusCode::TOO_MANY_REQUESTS => "the server asked the client to slow down",
        status if status.is_server_error() => "the Drive server is temporarily unavailable",
        _ => "the Drive server rejected the request",
    };
    DesktopError::Server {
        status: status.as_u16(),
        message: message.to_string(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read as _, Write as _};

    /// Answer one request on loopback and return its request line.
    pub(super) fn answer_once(
        status: &str,
        body: String,
    ) -> (Url, std::thread::JoinHandle<String>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let response = format!(
            "HTTP/1.1 {status}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        );
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            let read = stream.read(&mut request).unwrap();
            stream.write_all(response.as_bytes()).unwrap();
            let text = String::from_utf8_lossy(&request[..read]).into_owned();
            text.lines().next().unwrap().to_string()
        });
        (Url::parse(&format!("http://{address}/")).unwrap(), server)
    }

    /// Every upload gets this answer, so it must not look like the refusal of one
    /// file.
    #[test]
    fn a_full_workspace_is_told_from_other_refusals() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let create = |status: &str, message: &str| {
            let body = serde_json::json!({ "error": "validation_error", "message": message });
            let (base_url, server) = answer_once(status, body.to_string());
            let mut client = DriveHttpClient::new("https://drive.example").unwrap();
            client.base_url = base_url;
            let folder = client.create_folder("bearer", "workspace", None, "folder");
            let error = runtime.block_on(folder).unwrap_err();
            server.join().unwrap();
            error
        };
        let full = "validation error: not enough space left in this workspace";
        let error = create("400 Bad Request", full);
        assert!(matches!(error, DesktopError::StorageLimitReached));
        for (status, message) in [
            ("400 Bad Request", "validation error: invalid file name"),
            ("409 Conflict", full),
        ] {
            let error = create(status, message);
            assert!(matches!(error, DesktopError::Server { .. }), "{error}");
        }
    }

    #[test]
    fn scoped_generic_response_charges_bytes_and_blocks_a_second_request() {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let address = listener.local_addr().unwrap();
        let server = std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let mut request = [0_u8; 1024];
            assert!(stream.read(&mut request).unwrap() > 0);
            let body = br#"{"ok":true}"#;
            write!(
                stream,
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            )
            .unwrap();
            stream.write_all(body).unwrap();
        });
        let budget = SyncCycleBudget::with_manifest_transport_limit(
            crate::SyncPassLimits {
                max_requests: 1,
                ..crate::SyncPassLimits::default()
            },
            br#"{"ok":true}"#.len() - 1,
        );
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        runtime.block_on(async {
            let client = reqwest::Client::new();
            let url = format!("http://{address}/sync-response");
            let response = client
                .get(&url)
                .send_with_cycle_budget(Some(&budget))
                .await
                .unwrap();
            assert!(matches!(
                decode_json_limited_with_budget::<serde_json::Value>(
                    response,
                    MAX_ENVELOPE_JSON_BYTES,
                    "generic response",
                    Some(&budget),
                    false,
                )
                .await,
                Err(DesktopError::SyncCycleBudgetExceeded(_))
            ));
            assert!(matches!(
                client.get(&url).send_with_cycle_budget(Some(&budget)).await,
                Err(DesktopError::SyncCycleBudgetExceeded(_))
            ));
        });
        server.join().unwrap();
    }

    #[test]
    fn accepts_only_https_server_urls() {
        assert_eq!(
            DriveHttpClient::new("https://drive.example.test")
                .unwrap()
                .normalized_url(),
            "https://drive.example.test"
        );
        for insecure in [
            "http://127.0.0.1:8787",
            "http://localhost:8787",
            "http://drive.example.test",
        ] {
            assert!(matches!(
                DriveHttpClient::new(insecure),
                Err(DesktopError::InvalidServerUrl(_))
            ));
        }
    }

    pub(super) fn scoped_root(generation: u64) -> SyncRoot {
        SyncRoot {
            id: "item-grant:opaque-subject".to_string(),
            kind: SyncRootKind::ItemGrant,
            workspace_id: "workspace-1".to_string(),
            root_file_id: Some("folder-1".to_string()),
            grant_id: Some("grant-1".to_string()),
            owner_label: "Avery Example".to_string(),
            role: crate::SyncRootRole::Viewer,
            access_generation: generation,
            expires_at: None,
            label: "Projects".to_string(),
        }
    }
}
