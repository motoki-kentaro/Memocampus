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
    if reply.version != 1
        || reply.op != "read_token"
        || reply.request_id != request.id.to_string()
        || reply.instance_id != request.instance_id
    {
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
        let reply = |instance: &str| Exchange::Finished {
            stdout: serde_json::to_vec(&json!({
                "version": 1, "requestId": "3", "op": "read_token", "instanceId": instance,
                "outcome": "ok", "token": { "generation": id, "bearerToken": secret }
            }))
            .unwrap(),
            exit_code: 0,
        };
        assert!(!format!("{:?}", reply(id)).contains(&secret));
        assert!(
            matches!(classify(&request, reply(id)), TokenOutcome::Found { token, .. } if token.as_str() == secret)
        );
        assert!(matches!(
            classify(&request, reply("7c9e6679-7425-40de-944b-e07fc1f90ae7")),
            TokenOutcome::Expired
        ));
        assert!(matches!(
            crate::admin::classify(&request, reply(id)),
            crate::admin::AdminOutcome::Unknown(_)
        ));
    }
}
