//! Questions to Ottiri's access server (`services/push/ACCESS.md`): one signed request, one
//! JSON answer.
use crate::feed::agent;
use ottiri_protocol::ring::url::{ACCESS_URL, HOSTED_RELAY_URL, normalize_origin};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use std::{io::Read, time::Duration};

/// Tests only: `http://127.0.0.1:PORT`. Only a server on this machine counts.
pub const LOCAL_ACCESS_ENV: &str = "OTTIRI_LOCAL_ACCESS";
const LOCAL_RELAY_ENV: &str = "OTTIRI_LOCAL_RELAY";
const WHOLE: Duration = Duration::from_secs(30);
const ANSWER_MAX: u64 = 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Server {
    base: String,
    local: bool,
}

/// Why there is no answer. `code` is the server's, or `offline`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Refusal {
    pub code: String,
    pub text: String,
}

impl Refusal {
    fn offline(text: impl ToString) -> Self {
        Self {
            code: "offline".into(),
            text: text.to_string(),
        }
    }
}

#[derive(Deserialize)]
struct Refused {
    error: Reason,
}

#[derive(Deserialize)]
struct Reason {
    code: String,
    #[serde(default)]
    message: String,
}

impl Server {
    /// The server that gives access to `relay`. Somebody else's Relay has none.
    pub fn of(relay: &str) -> Result<Option<Self>, String> {
        Self::choose(
            relay,
            std::env::var(LOCAL_ACCESS_ENV).ok().as_deref(),
            std::env::var_os(LOCAL_RELAY_ENV).is_some(),
        )
    }

    fn choose(relay: &str, setting: Option<&str>, tested: bool) -> Result<Option<Self>, String> {
        if let Some(base) = setting {
            let port = base.strip_prefix("http://127.0.0.1:");
            if port.is_none_or(|port| port.parse::<u16>().is_err()) {
                return Err(format!("{LOCAL_ACCESS_ENV} needs http://127.0.0.1:PORT"));
            }
            return Ok(Some(Self {
                base: base.into(),
                local: true,
            }));
        }
        let ours = normalize_origin(HOSTED_RELAY_URL).ok();
        let same = ours.is_some() && normalize_origin(relay).ok() == ours;
        Ok((same && !tested).then(|| Self {
            base: ACCESS_URL.into(),
            local: false,
        }))
    }

    pub fn ask<T: DeserializeOwned>(&self, body: &impl Serialize) -> Result<T, Refusal> {
        let body = serde_json::to_vec(body).map_err(Refusal::offline)?;
        let request = agent(self.local)
            .post(format!("{}/v2/access", self.base))
            .header("content-type", "application/json")
            .config()
            .timeout_global(Some(WHOLE))
            .http_status_as_error(false)
            .build();
        let mut answer = request.send(&body[..]).map_err(Refusal::offline)?;
        let good = answer.status() == 200;
        let status = answer.status();
        let mut text = String::new();
        let mut reader = answer.body_mut().as_reader().take(ANSWER_MAX);
        reader.read_to_string(&mut text).map_err(Refusal::offline)?;
        if good {
            return serde_json::from_str(&text)
                .map_err(|_| Refusal::offline("the answer cannot be read"));
        }
        Err(match serde_json::from_str::<Refused>(&text) {
            Ok(refused) => Refusal {
                code: refused.error.code,
                text: refused.error.message,
            },
            Err(_) => Refusal::offline(format!("the server answered {status}")),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_ottiris_relay_has_the_access_server() {
        let choose = |relay, setting, tested| Server::choose(relay, setting, tested);
        let public = choose(HOSTED_RELAY_URL, None, false).unwrap().unwrap();
        assert_eq!(public.base, ACCESS_URL);
        assert!(!public.local);
        for other in [
            "wss://relay.example",
            "ws://127.0.0.1:1",
            "wss://relay.ottiri.com.example",
            "",
        ] {
            assert_eq!(choose(other, None, false), Ok(None), "{other}");
        }
        // A test never reaches the public one.
        assert_eq!(choose(HOSTED_RELAY_URL, None, true), Ok(None));
        let local = Some("http://127.0.0.1:8080");
        assert!(
            choose("ws://127.0.0.1:1", local, true)
                .unwrap()
                .unwrap()
                .local
        );
        for wrong in [
            "http://192.0.2.1:80",
            "http://127.0.0.1:80.example",
            "https://x",
        ] {
            assert!(choose("", Some(wrong), true).is_err(), "{wrong}");
        }
    }
}
