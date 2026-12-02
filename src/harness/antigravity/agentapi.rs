//! agy's `agentapi`: the hidden subcommand that posts a message to a
//! conversation, which starts a turn in an idle session. It reaches the
//! session's own language server, named by two variables agy sets only
//! for processes the agent's tools run, both new for every agy process.
//! It exits 0 even when it fails, printing `{"error": …}`.

use std::process::{Command, Stdio};
use std::time::Duration;

use serde_json::Value;

use super::BINARY;
use crate::bounded;
use crate::error::{PmError, Result};
use crate::state::runtime::{Endpoint, Inbound};

const ADDRESS_ENV: &str = "ANTIGRAVITY_LS_ADDRESS";
const TOKEN_ENV: &str = "ANTIGRAVITY_CSRF_TOKEN";
const CONVERSATION_ENV: &str = "ANTIGRAVITY_CONVERSATION_ID";

/// The variables agy gives its tools' processes, which pm unsets at spawn.
pub(in crate::harness) const ENV: &[&str] = &[
    ADDRESS_ENV,
    TOKEN_ENV,
    CONVERSATION_ENV,
    "ANTIGRAVITY_AGENTAPI_EXE",
    "ANTIGRAVITY_AGENT",
];

/// How long a post may take.
const POST_WITHIN: Duration = Duration::from_secs(15);

/// The inbound channel the environment `var` reads names, as agy gives it
/// to a process the agent's tool runs; `None` outside one.
pub(in crate::harness) fn from_tool_env(var: impl Fn(&str) -> Option<String>) -> Option<Inbound> {
    let set = |name| var(name).filter(|v| !v.is_empty());
    Some(Inbound {
        endpoint: Endpoint::Address(set(ADDRESS_ENV)?),
        token: Some(set(TOKEN_ENV)?),
        thread: Some(set(CONVERSATION_ENV)?),
    })
}

/// Post `text` to the conversation on `inbound`.
pub(in crate::harness) fn post(inbound: &Inbound, text: &str) -> Result<()> {
    let (Endpoint::Address(address), Some(token), Some(conversation)) =
        (&inbound.endpoint, &inbound.token, &inbound.thread)
    else {
        return Err(PmError::Agent(
            "its agy session reported no agentapi address, token and conversation".to_string(),
        ));
    };
    let mut command = Command::new(BINARY);
    command
        .args(["agentapi", "send-message", conversation, text])
        .env(ADDRESS_ENV, address)
        .env(TOKEN_ENV, token)
        .stdin(Stdio::null());
    let out = bounded::run(&mut command, POST_WITHIN)
        .map_err(|e| PmError::Agent(e.describe("`agy agentapi send-message`")))?;
    outcome(out.status.success(), &String::from_utf8_lossy(&out.stdout))
}

/// What a `send-message` that exited `success` with `stdout` says.
fn outcome(success: bool, stdout: &str) -> Result<()> {
    let error = serde_json::from_str::<Value>(stdout.trim())
        .ok()
        .and_then(|v| v.get("error")?.as_str().map(str::to_string));
    match (success, error) {
        (_, Some(error)) => Err(PmError::Agent(format!("agy agentapi: {error}"))),
        (false, None) => Err(PmError::Agent(format!(
            "agy agentapi failed: {}",
            stdout.trim()
        ))),
        (true, None) => Ok(()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_channel_needs_all_three_variables() {
        fn env<'a>(vars: &'a [(&str, &str)]) -> impl Fn(&str) -> Option<String> + 'a {
            move |name| {
                vars.iter()
                    .find(|(k, _)| *k == name)
                    .map(|(_, v)| v.to_string())
            }
        }
        let full = [
            (ADDRESS_ENV, "localhost:55426"),
            (TOKEN_ENV, "secret"),
            (CONVERSATION_ENV, "c12a"),
        ];
        assert_eq!(
            from_tool_env(env(&full)),
            Some(Inbound {
                endpoint: Endpoint::Address("localhost:55426".into()),
                token: Some("secret".into()),
                thread: Some("c12a".into()),
            })
        );
        assert_eq!(from_tool_env(env(&full[..2])), None);
        assert_eq!(
            from_tool_env(env(&[
                (ADDRESS_ENV, ""),
                (TOKEN_ENV, "secret"),
                (CONVERSATION_ENV, "c12a")
            ])),
            None
        );
    }

    #[test]
    fn an_error_printed_with_exit_zero_is_a_failure() {
        assert!(outcome(true, "").is_ok());
        assert!(outcome(true, "{\"ok\": true}").is_ok());
        let err = outcome(true, "{\n  \"error\": \"missing CSRF token\"\n}").unwrap_err();
        assert!(err.to_string().contains("missing CSRF token"), "{err}");
        assert!(outcome(false, "boom").is_err());
    }
}
