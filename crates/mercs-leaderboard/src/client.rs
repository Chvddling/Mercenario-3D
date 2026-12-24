//! talking to a server, for the game and the checker

use std::time::Duration;

use serde::de::DeserializeOwned;

use crate::{Board, Info, Job, Outcome, Player, Problem, RunStatus};

/// a server, and who's talking to it
#[derive(Clone, Debug)]
pub struct Client {
    base: String,
    key: String,
    agent: ureq::Agent,
}

/// "RebeccaCos2" -> "Rebecca": costumes are the same character
pub fn without_costume(character: &str) -> &str {
    let name = character.trim_end_matches(|c: char| c.is_ascii_digit());
    match name.strip_suffix("Cos") {
        Some(name) if !name.is_empty() => name,
        _ => character,
    }
}

/// the address as typed, w/ http put in and slashes at the end off
pub fn address(typed: &str) -> Option<String> {
    let typed = typed.trim().trim_end_matches('/');
    if typed.is_empty() || typed.contains(char::is_whitespace) {
        return None;
    }
    Some(if typed.starts_with("http://") || typed.starts_with("https://") { typed.to_owned() } else { format!("https://{typed}") })
}

impl Client {
    /// a player's: each server gets another key made of the player's own, so one can't play them on another
    pub fn player(address: &str, secret: &str) -> Client {
        Client::with_key(address, &crate::sha256(&format!("{secret} {}", address.to_ascii_lowercase())))
    }

    pub fn with_key(address: &str, key: &str) -> Client {
        // fails when there's one already, which is as good. (ring is deprecated there for having no post-quantum algorithms yet)
        #[allow(deprecated)]
        let _ = rustls::crypto::ring::default_provider().install_default();
        let agent = ureq::Agent::config_builder().timeout_global(Some(Duration::from_secs(60))).http_status_as_error(false).build().into();
        Client { base: format!("{address}/api/v1"), key: key.to_owned(), agent }
    }

    fn answer<T: DeserializeOwned>(answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<T, String> {
        let bytes = Client::bytes(answer)?;
        serde_json::from_slice(&bytes).map_err(|_| "the answer isn't a leaderboard server's".to_owned())
    }

    fn bytes(answer: Result<ureq::http::Response<ureq::Body>, ureq::Error>) -> Result<Vec<u8>, String> {
        let mut answer = answer.map_err(|error| format!("the server can't be reached: {error}"))?;
        let good = answer.status().is_success();
        let status = answer.status();
        let bytes = answer.body_mut().with_config().limit(crate::MAX_REPLAY as u64 + 1024).read_to_vec().map_err(|error| error.to_string())?;
        if good {
            return Ok(bytes);
        }
        Err(serde_json::from_slice::<Problem>(&bytes).map_or_else(|_| format!("the server answered {status}"), |problem| problem.error))
    }

    fn get<T: DeserializeOwned>(&self, path: &str) -> Result<T, String> {
        Client::answer(self.agent.get(format!("{}{path}", self.base)).call())
    }

    pub fn info(&self) -> Result<Info, String> {
        self.get("/info")
    }

    pub fn board(&self, mission: u32) -> Result<Board, String> {
        self.get(&format!("/boards/{mission}"))
    }

    pub fn run(&self, id: &str) -> Result<RunStatus, String> {
        self.get(&format!("/runs/{id}"))
    }

    pub fn replay(&self, id: &str) -> Result<Vec<u8>, String> {
        Client::bytes(self.agent.get(format!("{}/runs/{id}/replay", self.base)).header("Authorization", format!("Bearer {}", self.key)).call())
    }

    pub fn set_name(&self, name: &str) -> Result<Player, String> {
        let body = serde_json::to_vec(&Player { name: name.to_owned() }).map_err(|error| error.to_string())?;
        Client::answer(self.agent.put(format!("{}/me", self.base)).header("Authorization", format!("Bearer {}", self.key)).send(&body))
    }

    pub fn upload(&self, packed: &[u8]) -> Result<RunStatus, String> {
        Client::answer(self.agent.post(format!("{}/runs", self.base)).header("Authorization", format!("Bearer {}", self.key)).send(packed))
    }

    /// the checker's: the next replay waiting
    pub fn next_job(&self) -> Result<Option<Job>, String> {
        Client::answer(self.agent.post(format!("{}/check/next", self.base)).header("Authorization", format!("Bearer {}", self.key)).send_empty())
    }

    pub fn checked(&self, id: &str, outcome: &Outcome) -> Result<RunStatus, String> {
        let body = serde_json::to_vec(outcome).map_err(|error| error.to_string())?;
        Client::answer(self.agent.post(format!("{}/check/{id}", self.base)).header("Authorization", format!("Bearer {}", self.key)).send(&body))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn costumes_and_addresses() {
        assert_eq!((without_costume("RebeccaCos2"), without_costume("HUNK"), without_costume("Chris")), ("Rebecca", "HUNK", "Chris"));
        assert_eq!(address(" runs.example.com/ ").as_deref(), Some("https://runs.example.com"));
        assert_eq!(address("http://192.168.1.5:8733").as_deref(), Some("http://192.168.1.5:8733"));
        assert_eq!(address("  "), None);
    }
}
