//! The dedicated connection credential reply. The normal administrative classifier and
//! snapshots never receive it.
use crate::admin::{AdminRequest, Exchange};
use serde::Deserialize;

#[derive(Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn as_str(&self) -> &str {
        &self.0
    }

    fn valid(&self) -> bool {
        self.0.len() == 64
            && self
                .0
                .bytes()
                .all(|byte| byte.is_ascii_digit() || (b'a'..=b'f').contains(&byte))
    }
}

impl Drop for Secret {
    fn drop(&mut self) {
        // SAFETY: zero is valid UTF-8.
        let bytes = unsafe { self.0.as_bytes_mut() };
        bytes.fill(0);
        std::hint::black_box(bytes);
    }
}

pub enum TokenOutcome {
    Found { generation: String, token: Secret },
    NotIssued,
    NotApproved,
    TargetMismatch,
    ApprovalUnverified,
    DeletionBlocked,
    Unavailable,
    Invalid,
    Io,
    Expired,
    ControllerEnded,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RegenerationOutcome {
    Updated,
    Rejected,
    Failed,
    Unknown,
    NotStarted,
    StopUnconfirmed,
}

pub struct RegenerationRequest {
    pub(crate) request: AdminRequest,
    pub(crate) revision: u64,
    pub(crate) generation: String,
    pub(crate) cancel: crate::admin::CancelToken,
    pub(crate) target: crate::manager::RegenerationTarget,
}

pub struct RegenerationCompletion {
    pub(crate) outcome: RegenerationOutcome,
    pub(crate) restart: bool,
    pub(crate) was_running: bool,
    pub(crate) target: crate::manager::RegenerationTarget,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct RegenerationReply {
    version: u64,
    op: String,
    request_id: String,
    instance_id: String,
    outcome: String,
    #[serde(default, deserialize_with = "error_if_present")]
    error: Option<String>,
}

fn error_if_present<'de, D: serde::Deserializer<'de>>(
    input: D,
) -> Result<Option<String>, D::Error> {
    String::deserialize(input).map(Some)
}
pub(crate) fn classify_regeneration(
    request: &AdminRequest,
    exchange: Exchange,
) -> RegenerationOutcome {
    use RegenerationOutcome::*;
    let Exchange::Finished {
        mut stdout,
        exit_code,
    } = exchange
    else {
        return if matches!(exchange, Exchange::NotStarted(_)) {
            NotStarted
        } else {
            Unknown
        };
    };
    let parsed = serde_json::from_slice::<RegenerationReply>(&stdout);
    stdout.fill(0);
    std::hint::black_box(stdout);
    let Ok(reply) = parsed else { return Unknown };
    if reply.version != 1
        || reply.op != "regenerate_token"
        || reply.request_id != request.id.to_string()
        || reply.instance_id != request.instance_id
    {
        return Unknown;
    }
    match (exit_code, reply.outcome.as_str(), reply.error.as_deref()) {
        (0, "ok", None) => Updated,
        (
            11,
            "rejected",
            Some(
                "not_approved"
                | "target_mismatch"
                | "approval_unverified"
                | "approval_generation_changed"
                | "token_io_failed"
                | "token_file_invalid"
                | "token_unavailable",
            ),
        ) => Rejected,
        (12, "failed", Some("token_random_failed" | "token_io_failed")) => Failed,
        _ => Unknown,
    }
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Reply {
    version: u64,
    request_id: String,
    op: String,
    instance_id: String,
    outcome: String,
    error: Option<String>,
    token: Option<Credential>,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
struct Credential {
    generation: String,
    bearer_token: Secret,
}

pub(crate) fn classify(request: &AdminRequest, exchange: Exchange) -> TokenOutcome {
    let Exchange::Finished {
        mut stdout,
        exit_code,
    } = exchange
    else {
        return if matches!(
            exchange,
            Exchange::Cancelled | Exchange::NotStarted(crate::admin::NotStarted::Cancelled)
        ) {
            TokenOutcome::Expired
        } else {
            TokenOutcome::Unavailable
        };
    };
    let reply = serde_json::from_slice::<Reply>(&stdout);
    stdout.fill(0);
    std::hint::black_box(stdout);
    let Ok(reply) = reply else {
        return TokenOutcome::Invalid;
    };
    if reply.version != 1 || reply.op != "read_token" {
        return TokenOutcome::Invalid;
    }
    if reply.request_id != request.id.to_string() || reply.instance_id != request.instance_id {
        return TokenOutcome::Expired;
    }
    match (
        exit_code,
        reply.outcome.as_str(),
        reply.error.as_deref(),
        reply.token,
    ) {
        (0, "ok", None, Some(token))
            if token.bearer_token.valid() && crate::settings::is_instance_id(&token.generation) =>
        {
            TokenOutcome::Found {
                generation: token.generation,
                token: token.bearer_token,
            }
        }
        (11, "rejected", Some(error), None) => match error {
            "not_issued" => TokenOutcome::NotIssued,
            "not_approved" => TokenOutcome::NotApproved,
            "target_mismatch" => TokenOutcome::TargetMismatch,
            "approval_unverified" => TokenOutcome::ApprovalUnverified,
            "token_file_invalid" => TokenOutcome::Invalid,
            "token_io_failed" => TokenOutcome::Io,
            _ => TokenOutcome::Unavailable,
        },
        _ => TokenOutcome::Invalid,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::admin::AdminOp;
    use serde_json::json;

    #[test]
    fn regeneration_success_requires_an_exact_correlated_receipt() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let request = AdminRequest {
            id: 3,
            origin: 1,
            op: AdminOp::Status,
            instance_id: id.into(),
            vault_path: None,
        };
        let reply = json!({"version":1, "op":"regenerate_token", "requestId":"3", "instanceId":id, "outcome":"ok"});
        let parse = |value: &serde_json::Value, exit_code| {
            classify_regeneration(
                &request,
                Exchange::Finished {
                    stdout: serde_json::to_vec(value).unwrap(),
                    exit_code,
                },
            )
        };
        assert_eq!(parse(&reply, 0), RegenerationOutcome::Updated);
        assert_eq!(parse(&reply, 12), RegenerationOutcome::Unknown);
        for (field, value) in [
            ("requestId", json!("4")),
            ("op", json!("status")),
            ("version", json!(2)),
            ("instanceId", json!("7c9e6679-7425-40de-944b-e07fc1f90ae7")),
            ("token", json!({})),
            ("error", serde_json::Value::Null),
        ] {
            let mut bad = reply.clone();
            bad[field] = value;
            assert_eq!(parse(&bad, 0), RegenerationOutcome::Unknown);
        }
        assert_eq!(
            classify_regeneration(&request, Exchange::Cancelled),
            RegenerationOutcome::Unknown
        );
    }

    #[test]
    fn token_reply_requires_the_requested_instance_and_is_not_a_normal_admin_result() {
        let id = "0f8fad5b-d9cb-469f-a165-70867728950e";
        let request = AdminRequest {
            id: 3,
            origin: 1,
            op: AdminOp::Status,
            instance_id: id.into(),
            vault_path: None,
        };
        let secret = "a".repeat(64);
        let reply = |version, op, request_id, instance: &str| Exchange::Finished {
            stdout: serde_json::to_vec(&json!({
                "version": version, "requestId": request_id, "op": op, "instanceId": instance,
                "outcome": "ok", "token": { "generation": id, "bearerToken": secret }
            }))
            .unwrap(),
            exit_code: 0,
        };
        let good = || reply(1, "read_token", "3", id);
        assert!(!format!("{:?}", good()).contains(&secret));
        assert!(
            matches!(classify(&request, good()), TokenOutcome::Found { token, .. } if token.as_str() == secret)
        );
        assert!(matches!(
            classify(
                &request,
                reply(1, "read_token", "3", "7c9e6679-7425-40de-944b-e07fc1f90ae7")
            ),
            TokenOutcome::Expired
        ));
        assert!(matches!(
            crate::admin::classify(&request, good()),
            crate::admin::AdminOutcome::Unknown(_)
        ));
        for bad in [reply(2, "read_token", "3", id), reply(1, "status", "3", id)] {
            assert!(matches!(classify(&request, bad), TokenOutcome::Invalid));
        }
        assert!(matches!(
            classify(&request, reply(1, "read_token", "4", id)),
            TokenOutcome::Expired
        ));
    }
}
