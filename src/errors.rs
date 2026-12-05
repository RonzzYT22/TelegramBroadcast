use grammers_client::InvocationError;
use std::time::Duration;
use thiserror::Error;

#[derive(Debug, Clone, PartialEq, Eq, Error)]
pub enum Outcome {
    #[error("FLOOD_WAIT_{0}")]
    FloodWait(u64),
    #[error("SLOW_MODE_WAIT_{0}")]
    SlowMode(u64),
    #[error("{0}")]
    AutoBlacklist(String),
    #[error("{0}")]
    AbortAll(String),
    #[error("{0}")]
    Transient(String),
    #[error("{0}")]
    Failed(String),
}

pub fn classify(err: &InvocationError) -> Outcome {
    match err {
        InvocationError::Rpc(rpc) => classify_rpc(&rpc.name, rpc.value, rpc.code),
        InvocationError::Io(_) | InvocationError::Transport(_) | InvocationError::Dropped(_) => {
            Outcome::Transient(err.to_string())
        }
        _ => Outcome::Failed(err.to_string()),
    }
}

pub fn classify_rpc(name: &str, value: Option<u32>, code: i32) -> Outcome {
    match name {
        "FLOOD_WAIT" => Outcome::FloodWait(u64::from(value.unwrap_or(30))),
        "SLOW_MODE_WAIT" => Outcome::SlowMode(u64::from(value.unwrap_or(30))),
        "PEER_FLOOD" => Outcome::AbortAll("PEER_FLOOD".to_string()),
        "CHAT_WRITE_FORBIDDEN"
        | "USER_BANNED_IN_CHANNEL"
        | "CHANNEL_PRIVATE"
        | "USER_NOT_PARTICIPANT"
        | "CHAT_RESTRICTED"
        | "CHAT_ADMIN_REQUIRED" => Outcome::AutoBlacklist(name.to_string()),
        _ if code >= 500 => Outcome::Transient(format!("RPC_{code}_{name}")),
        other => Outcome::Failed(other.to_string()),
    }
}

/// Menentukan durasi tunggu sebelum retry berikutnya, atau `None` jika tidak perlu retry.
/// `attempt` dimulai dari 0 untuk kegagalan pertama.
pub fn retry_delay(
    outcome: &Outcome,
    attempt: u32,
    max_flood_wait_secs: u64,
    max_slowmode_wait_secs: u64,
) -> Option<Duration> {
    match outcome {
        Outcome::FloodWait(secs) if *secs <= max_flood_wait_secs && attempt < 1 => {
            Some(Duration::from_secs(secs.saturating_add(2)))
        }
        Outcome::SlowMode(secs) if *secs <= max_slowmode_wait_secs && attempt < 1 => {
            Some(Duration::from_secs(secs.saturating_add(1)))
        }
        Outcome::Transient(_) if attempt < 2 => {
            Some(Duration::from_secs(3 * u64::from(attempt + 1)))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use grammers_mtsender::RpcError;

    fn rpc_err(code: i32, name: &str, value: Option<u32>) -> InvocationError {
        InvocationError::Rpc(RpcError {
            code,
            name: name.to_string(),
            value,
            caused_by: None,
        })
    }

    #[test]
    fn classifies_all_telegram_error_types() {
        assert_eq!(
            classify(&rpc_err(420, "FLOOD_WAIT", Some(45))),
            Outcome::FloodWait(45)
        );
        assert_eq!(
            classify(&rpc_err(420, "SLOW_MODE_WAIT", Some(15))),
            Outcome::SlowMode(15)
        );
        assert_eq!(
            classify(&rpc_err(400, "PEER_FLOOD", None)),
            Outcome::AbortAll("PEER_FLOOD".into())
        );

        for name in [
            "CHAT_WRITE_FORBIDDEN",
            "USER_BANNED_IN_CHANNEL",
            "CHANNEL_PRIVATE",
            "USER_NOT_PARTICIPANT",
            "CHAT_RESTRICTED",
            "CHAT_ADMIN_REQUIRED",
        ] {
            assert_eq!(
                classify(&rpc_err(403, name, None)),
                Outcome::AutoBlacklist(name.to_string())
            );
        }

        assert!(matches!(
            classify(&rpc_err(500, "INTERNAL", None)),
            Outcome::Transient(_)
        ));
        assert!(matches!(
            classify(&InvocationError::Io(std::io::Error::new(
                std::io::ErrorKind::ConnectionReset,
                "reset"
            ))),
            Outcome::Transient(_)
        ));
        assert_eq!(
            classify(&rpc_err(400, "MESSAGE_TOO_LONG", None)),
            Outcome::Failed("MESSAGE_TOO_LONG".into())
        );
    }

    #[test]
    fn retry_stops_at_configured_limits() {
        let flood_ok = Outcome::FloodWait(10);
        assert_eq!(
            retry_delay(&flood_ok, 0, 600, 30),
            Some(Duration::from_secs(12))
        );
        assert_eq!(retry_delay(&flood_ok, 1, 600, 30), None);

        let flood_too_long = Outcome::FloodWait(700);
        assert_eq!(retry_delay(&flood_too_long, 0, 600, 30), None);

        let slow_ok = Outcome::SlowMode(20);
        assert_eq!(
            retry_delay(&slow_ok, 0, 600, 30),
            Some(Duration::from_secs(21))
        );
        assert_eq!(retry_delay(&slow_ok, 1, 600, 30), None);

        let slow_too_long = Outcome::SlowMode(60);
        assert_eq!(retry_delay(&slow_too_long, 0, 600, 30), None);

        let net = Outcome::Transient("io".into());
        assert_eq!(retry_delay(&net, 0, 600, 30), Some(Duration::from_secs(3)));
        assert_eq!(retry_delay(&net, 1, 600, 30), Some(Duration::from_secs(6)));
        assert_eq!(retry_delay(&net, 2, 600, 30), None);

        assert_eq!(
            retry_delay(&Outcome::AbortAll("PEER_FLOOD".into()), 0, 600, 30),
            None
        );
        assert_eq!(
            retry_delay(
                &Outcome::AutoBlacklist("CHAT_RESTRICTED".into()),
                0,
                600,
                30
            ),
            None
        );
    }
}
