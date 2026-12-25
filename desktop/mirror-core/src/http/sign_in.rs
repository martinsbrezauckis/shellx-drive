//! The server behind an address, signing in and out, and ending other sessions.

use super::*;

#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ServerValidation {
    pub normalized_url: String,
    pub setup_required: bool,
}

/// Deliberately not `Debug`: a debugger or accidental structured log must not
/// print a bearer token returned by password login.
pub enum LoginOutcome {
    Authenticated {
        bearer_token: String,
        account_email: String,
        is_admin: bool,
        session_id: String,
        expires_at: DateTime<Utc>,
    },
    RequiresSecondFactor {
        account_email: String,
    },
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum LogoutOutcome {
    Revoked,
    AlreadyInvalid,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum RemoteSessionRevocationOutcome {
    Revoked,
    AlreadyAbsent,
}

impl DriveHttpClient {
    /// Verify that this is a reachable Drive local-auth server before a
    /// password is sent. The response contains no account secret.
    pub async fn validate_server(&self) -> Result<ServerValidation> {
        self.read_bootstrap_status()
            .await
            .map_err(|error| match error {
                // It is there, but it cannot answer at the moment.
                DesktopError::Http(_)
                | DesktopError::Server {
                    status: 429 | 500..=599,
                    ..
                } => error,
                error => DesktopError::InvalidState(format!("no Drive server answers: {error}")),
            })
    }

    async fn read_bootstrap_status(&self) -> Result<ServerValidation> {
        let response = self
            .request(Method::GET, "/auth/bootstrap/status")
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let response = require_success(response).await?;
        let body: BootstrapStatus = self
            .decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, "bootstrap status")
            .await?;
        Ok(ServerValidation {
            normalized_url: self.normalized_url().to_string(),
            setup_required: body.required,
        })
    }

    pub async fn login_password(&self, email: &str, password: &str) -> Result<LoginOutcome> {
        self.login(LoginPayload {
            email,
            password,
            totp_code: None,
            recovery_code: None,
        })
        .await
    }

    /// Continues the same login contract in-place after a 202, using exactly
    /// one of a TOTP code or recovery code. The original password remains only
    /// in the caller's transient form state.
    pub async fn continue_login(
        &self,
        email: &str,
        password: &str,
        totp_code: Option<&str>,
        recovery_code: Option<&str>,
    ) -> Result<LoginOutcome> {
        if totp_code.is_some() == recovery_code.is_some() {
            return Err(DesktopError::InvalidState(
                "provide exactly one TOTP code or recovery code".to_string(),
            ));
        }
        self.login(LoginPayload {
            email,
            password,
            totp_code,
            recovery_code,
        })
        .await
    }

    async fn login(&self, payload: LoginPayload<'_>) -> Result<LoginOutcome> {
        let response = self
            .request(Method::POST, "/auth/login")
            .json(&serde_json::json!({
                "email": payload.email,
                "password": payload.password,
                "totp_code": payload.totp_code,
                "recovery_code": payload.recovery_code,
                "cookie_only": false,
            }))
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        let status = response.status();
        if status != StatusCode::OK && status != StatusCode::ACCEPTED {
            return Err(server_error(status));
        }
        let login: LoginResponse = self
            .decode_json_limited(response, MAX_ENVELOPE_JSON_BYTES, "login")
            .await?;
        if status == StatusCode::ACCEPTED || login.requires_2fa {
            return Ok(LoginOutcome::RequiresSecondFactor {
                account_email: login.actor,
            });
        }
        authenticated_login_outcome(self.normalized_url(), login)
    }

    pub async fn logout(&self, bearer_token: &str) -> Result<LogoutOutcome> {
        let response = self
            .authorized(Method::POST, "/auth/logout", bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        logout_outcome_for_status(response.status())
    }

    /// Revoke one exact older session using a freshly authenticated session
    /// for the same account. A missing actor-scoped target is terminal; an
    /// invalid candidate bearer or transient server failure remains retryable.
    pub async fn revoke_session(
        &self,
        bearer_token: &str,
        session_id: &str,
    ) -> Result<RemoteSessionRevocationOutcome> {
        let response = self
            .http
            .post(self.session_revocation_url(session_id)?)
            .bearer_auth(bearer_token)
            .send_with_cycle_budget(self.cycle_budget.as_ref())
            .await?;
        remote_session_revocation_outcome_for_status(response.status())
    }

    fn session_revocation_url(&self, session_id: &str) -> Result<Url> {
        if session_id.is_empty() || session_id.len() > 128 {
            return Err(DesktopError::InvalidState(
                "remote-session ID is empty or exceeds its bound".to_string(),
            ));
        }
        let mut url = self.url("/auth/sessions/");
        url.path_segments_mut()
            .map_err(|_| {
                DesktopError::InvalidState(
                    "Drive server URL cannot contain path segments".to_string(),
                )
            })?
            .pop_if_empty()
            .push(session_id)
            .push("revoke");
        Ok(url)
    }
}

fn authenticated_login_outcome(server_url: &str, login: LoginResponse) -> Result<LoginOutcome> {
    let bearer_token = login.token.ok_or_else(|| {
        DesktopError::InvalidState("server did not issue a bearer session token".to_string())
    })?;
    let session_id = login.session_id.ok_or_else(|| {
        DesktopError::InvalidState("server did not bind login to a session ID".to_string())
    })?;
    let expires_at = login.expires_at.ok_or_else(|| {
        DesktopError::InvalidState("server did not bind login to a session expiry".to_string())
    })?;
    let response_record = RemoteSessionRecord::from_login_response(
        server_url,
        &login.actor,
        &session_id,
        &expires_at,
    )?;
    let token_record =
        RemoteSessionRecord::from_local_bearer(server_url, &login.actor, &bearer_token)
            .ok_or_else(|| {
                DesktopError::InvalidState(
                    "Drive login token did not match the local-session contract".to_string(),
                )
            })?;
    if response_record.expires_at <= Utc::now() {
        return Err(DesktopError::InvalidState(
            "Drive login returned an expired session".to_string(),
        ));
    }
    if response_record.session_id != token_record.session_id
        || response_record.expires_at.timestamp() != token_record.expires_at.timestamp()
    {
        return Err(DesktopError::InvalidState(
            "Drive login response did not match its bearer session".to_string(),
        ));
    }
    Ok(LoginOutcome::Authenticated {
        bearer_token,
        account_email: response_record.account_email,
        is_admin: login.is_admin,
        session_id: response_record.session_id,
        expires_at: response_record.expires_at,
    })
}

fn logout_outcome_for_status(status: StatusCode) -> Result<LogoutOutcome> {
    match status {
        status if status.is_success() => Ok(LogoutOutcome::Revoked),
        StatusCode::UNAUTHORIZED => Ok(LogoutOutcome::AlreadyInvalid),
        status => Err(server_error(status)),
    }
}

fn remote_session_revocation_outcome_for_status(
    status: StatusCode,
) -> Result<RemoteSessionRevocationOutcome> {
    match status {
        status if status.is_success() => Ok(RemoteSessionRevocationOutcome::Revoked),
        StatusCode::NOT_FOUND => Ok(RemoteSessionRevocationOutcome::AlreadyAbsent),
        status => Err(server_error(status)),
    }
}

struct LoginPayload<'a> {
    email: &'a str,
    password: &'a str,
    totp_code: Option<&'a str>,
    recovery_code: Option<&'a str>,
}

#[derive(Deserialize)]
struct BootstrapStatus {
    required: bool,
}

#[derive(Deserialize)]
struct LoginResponse {
    token: Option<String>,
    session_id: Option<String>,
    actor: String,
    is_admin: bool,
    requires_2fa: bool,
    expires_at: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::tests::answer_once;
    use base64::{engine::general_purpose::URL_SAFE_NO_PAD, Engine as _};
    use chrono::Duration;

    fn local_login_response(
        actor: &str,
        response_session_id: &str,
        token_session_id: &str,
        expires_at: DateTime<Utc>,
    ) -> LoginResponse {
        let claims = serde_json::json!({
            "jti": token_session_id,
            "email": actor,
            "issuer": "local-password",
            "subject": "local-password",
            "expires_at": expires_at.timestamp(),
            "admin": false,
        });
        let encoded = URL_SAFE_NO_PAD.encode(serde_json::to_vec(&claims).unwrap());
        LoginResponse {
            token: Some(format!("sso.v1.{encoded}.opaque-signature")),
            session_id: Some(response_session_id.to_string()),
            actor: actor.to_string(),
            is_admin: false,
            requires_2fa: false,
            expires_at: Some(expires_at.to_rfc3339()),
        }
    }

    #[test]
    fn an_address_without_a_drive_server_is_told_from_a_server_with_a_problem() {
        let runtime = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let validate = |status: &str, body: &str| {
            let (base_url, server) = answer_once(status, body.to_string());
            let mut client = DriveHttpClient::new("https://drive.example").unwrap();
            client.base_url = base_url;
            let result = runtime.block_on(client.validate_server());
            server.join().unwrap();
            result
        };
        assert!(validate("200 OK", r#"{"required":false}"#).is_ok());
        for (status, body) in [("404 Not Found", ""), ("200 OK", "<html>A shop</html>")] {
            let text = validate(status, body).unwrap_err().for_person();
            assert!(
                text.starts_with("There is no ShellX Drive server"),
                "{text}"
            );
        }
        let text = validate("502 Bad Gateway", "").unwrap_err().for_person();
        assert!(text.starts_with("The server has a problem"), "{text}");
    }

    #[test]
    fn login_binds_actor_session_and_expiry_to_the_issued_bearer() {
        let expires_at = Utc::now() + Duration::hours(1);
        let outcome = authenticated_login_outcome(
            "https://drive.example.test",
            local_login_response(
                "Person@Example.Test",
                "session-42",
                "session-42",
                expires_at,
            ),
        )
        .unwrap();
        assert!(matches!(
            outcome,
            LoginOutcome::Authenticated {
                account_email,
                session_id,
                ..
            } if account_email == "person@example.test" && session_id == "session-42"
        ));
        assert!(authenticated_login_outcome(
            "https://drive.example.test",
            local_login_response(
                "person@example.test",
                "confused-session",
                "session-42",
                expires_at,
            ),
        )
        .is_err());
    }

    #[test]
    fn exact_session_revoke_has_terminal_and_retryable_statuses() {
        let client = DriveHttpClient::new("https://drive.example.test/base").unwrap();
        assert_eq!(
            client
                .session_revocation_url("session-42")
                .unwrap()
                .as_str(),
            "https://drive.example.test/base/auth/sessions/session-42/revoke"
        );
        assert!(client.session_revocation_url("").is_err());
        assert_eq!(
            logout_outcome_for_status(StatusCode::UNAUTHORIZED).unwrap(),
            LogoutOutcome::AlreadyInvalid
        );
        assert_eq!(
            remote_session_revocation_outcome_for_status(StatusCode::NOT_FOUND).unwrap(),
            RemoteSessionRevocationOutcome::AlreadyAbsent
        );
        assert!(remote_session_revocation_outcome_for_status(StatusCode::UNAUTHORIZED).is_err());
        assert!(
            remote_session_revocation_outcome_for_status(StatusCode::SERVICE_UNAVAILABLE).is_err()
        );
    }
}
