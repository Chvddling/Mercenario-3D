//! leaderboards: runs uploaded to a server a host runs (crates/mercs-leaderboard), and its boards shown
//!
//! Nothing talks to any server until the player puts an address in and connects. From then on every match that ends on
//! the results screen goes up by itself; the server's checker plays the replay and its numbers count. How a replay's
//! upload went is kept in its folder (upload.toml), so one that couldn't go up is tried again later.

use std::path::{Path, PathBuf};
use std::sync::mpsc::{channel, Receiver, Sender};
use std::time::{Duration, Instant};

use mercs_leaderboard::client::{address, Client};
use mercs_leaderboard::{pack, Board, Info, RunStatus, Status, RULES};
use serde::{Deserialize, Serialize};

use crate::mercs3d_replay::ReplayEntry;

const UPLOAD: &str = "upload.toml";
/// how long until a try that failed or a run still waiting is looked at again
const AGAIN: Duration = Duration::from_secs(45);

/// leaderboard.toml, apart from the other settings since those go into replays and this has the player's key
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct BoardSettings {
    /// empty for none
    pub server: String,
    pub name: String,
    /// matches go up by themselves
    pub upload: bool,
    /// the player's key: whoever has it is them
    pub key: String,
    /// when the server was set, seconds since 1970: matches from b4 stay here
    pub since: i64,
}

impl Default for BoardSettings {
    fn default() -> BoardSettings {
        BoardSettings { server: String::new(), name: String::new(), upload: true, key: String::new(), since: 0 }
    }
}

/// how a replay's upload went, upload.toml in its folder
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Uploaded {
    pub server: String,
    #[serde(flatten)]
    pub run: RunStatus,
}

impl Uploaded {
    pub fn of(dir: &Path) -> Option<Uploaded> {
        toml::from_str(&std::fs::read_to_string(dir.join(UPLOAD)).ok()?).ok()
    }

    pub fn line(&self) -> String {
        match (&self.run.status, &self.run.reason) {
            (Status::Pending, _) => "Uploaded, waiting to be checked".into(),
            (Status::Valid, _) => "On the leaderboard".into(),
            (Status::Beaten | Status::NotBetter, _) => "Not on the leaderboard: you have a better run with this character".into(),
            (Status::Rejected, Some(reason)) => format!("Turned down: {reason}"),
            (Status::Rejected, None) => "Turned down".into(),
            (Status::Removed, _) => "Taken off the leaderboard by its host".into(),
        }
    }
}

enum Event {
    Connected(String, String, Result<Info, String>),
    Uploaded(PathBuf, String, Result<RunStatus, String>),
    Board(u32, Result<Board, String>),
    Replay(String, Result<PathBuf, String>),
}

/// what the panel should do w/ what came in
pub enum News {
    Toast(String),
    /// a board's replay is here to be watched, w/ who played it
    Watch(PathBuf, String),
}

pub struct Leaderboard {
    path: Option<PathBuf>,
    /// where the replays of others go
    downloads: Option<PathBuf>,
    pub settings: BoardSettings,
    pub typed_server: String,
    pub typed_name: String,
    pub info: Option<Info>,
    pub notice: Option<String>,
    pub mission: u32,
    pub board: Option<Result<Board, String>>,
    pub connecting: bool,
    pub loading: bool,
    /// the run whose replay is on its way
    pub fetching: Option<String>,
    uploading: bool,
    next_look: Instant,
    send: Sender<Event>,
    receive: Receiver<Event>,
}

impl Leaderboard {
    pub fn new(data_dir: Option<&Path>) -> Leaderboard {
        let dir = data_dir.map(|dir| dir.join("mercs3d"));
        let path = dir.as_ref().map(|dir| dir.join("leaderboard.toml"));
        let settings: BoardSettings = path.as_deref().and_then(|path| std::fs::read_to_string(path).ok()).and_then(|text| toml::from_str(&text).ok()).unwrap_or_default();
        let (send, receive) = channel();
        Leaderboard {
            path,
            downloads: dir.map(|dir| dir.join("leaderboard-replays")),
            typed_server: settings.server.clone(),
            typed_name: settings.name.clone(),
            settings,
            info: None,
            notice: None,
            mission: 0,
            board: None,
            connecting: false,
            loading: false,
            fetching: None,
            uploading: false,
            next_look: Instant::now(),
            send,
            receive,
        }
    }

    pub fn connected(&self) -> bool {
        !self.settings.server.is_empty() && !self.settings.key.is_empty()
    }

    pub fn path(&self) -> Option<&Path> {
        self.path.as_deref()
    }

    pub fn save(&mut self) {
        let Some(path) = &self.path else { return };
        let written = toml::to_string(&self.settings).map_err(|error| error.to_string()).and_then(|text| {
            path.parent().map_or(Ok(()), std::fs::create_dir_all).and_then(|()| std::fs::write(path, text)).map_err(|error| error.to_string())
        });
        if let Err(error) = written {
            self.notice = Some(format!("The leaderboard settings couldn't be saved: {error}"));
        }
    }

    fn client(&self) -> Client {
        Client::player(&self.settings.server, &self.settings.key)
    }

    /// asks the server typed in whether it's one, and to take the player's name
    pub fn connect(&mut self) {
        let Some(server) = address(&self.typed_server) else {
            self.notice = Some("Put in the server's address first.".into());
            return;
        };
        if self.settings.key.is_empty() {
            self.settings.key = mercs_leaderboard::random_key();
            self.save();
        }
        let (send, name, client) = (self.send.clone(), self.typed_name.trim().to_owned(), Client::player(&server, &self.settings.key));
        self.connecting = true;
        self.notice = None;
        std::thread::spawn(move || {
            let answer = client.info().and_then(|info| client.set_name(&name).map(|_| info));
            let _ = send.send(Event::Connected(server, name, answer));
        });
    }

    pub fn disconnect(&mut self) {
        self.settings.server.clear();
        self.info = None;
        self.board = None;
        self.save();
    }

    pub fn show(&mut self, mission: u32) {
        self.mission = mission;
        self.board = None;
        self.loading = true;
        let (send, client) = (self.send.clone(), self.client());
        std::thread::spawn(move || {
            let _ = send.send(Event::Board(mission, client.board(mission)));
        });
    }

    /// gets a run's replay to watch
    pub fn fetch(&mut self, id: &str, title: String) {
        let Some(dir) = self.downloads.as_ref().map(|downloads| downloads.join(id)) else { return };
        self.fetching = Some(id.to_owned());
        let (send, client, id) = (self.send.clone(), self.client(), id.to_owned());
        std::thread::spawn(move || {
            let got = if dir.join("meta.toml").exists() {
                Ok(dir)
            } else {
                client.replay(&id).and_then(|packed| pack::unpack(&packed, &dir)).map(|()| dir)
            };
            let _ = send.send(Event::Replay(title, got));
        });
    }

    /// now and then: takes what came in, sends up what hasn't gone yet, asks after what waits
    pub fn tick(&mut self, replays: &[ReplayEntry]) -> Vec<News> {
        let mut news = Vec::new();
        while let Ok(event) = self.receive.try_recv() {
            self.take(event, &mut news);
        }
        if self.connected() && !self.uploading && Instant::now() >= self.next_look {
            self.next_look = Instant::now() + AGAIN;
            self.look(replays);
        }
        news
    }

    /// a match was just saved, no need to wait for the next look
    pub fn hurry(&mut self) {
        self.next_look = Instant::now();
    }

    /// the tab opens on the mission played last
    pub fn played(&mut self, mission: u32) {
        if self.board.is_none() && !self.loading || self.mission != mission {
            self.mission = mission;
            self.board = None;
        }
    }

    fn look(&mut self, replays: &[ReplayEntry]) {
        let server = self.settings.server.clone();
        for entry in replays {
            let was = Uploaded::of(&entry.dir).filter(|was| was.server == server);
            let ask = match &was {
                Some(was) if was.run.status == Status::Pending => Some(was.run.id.clone()),
                Some(_) => continue,
                None if self.settings.upload && entry.meta.rules == RULES && !entry.whole() && entry.meta.recorded >= self.settings.since => None,
                None => continue,
            };
            // one at a time; the next look comes right after one that worked
            let (send, client, dir) = (self.send.clone(), self.client(), entry.dir.clone());
            self.uploading = true;
            std::thread::spawn(move || {
                let answer = match ask {
                    Some(id) => client.run(&id),
                    None => pack::pack(&dir).and_then(|packed| client.upload(&packed)),
                };
                let _ = send.send(Event::Uploaded(dir, server, answer));
            });
            return;
        }
    }

    fn take(&mut self, event: Event, news: &mut Vec<News>) {
        match event {
            Event::Connected(server, name, answer) => {
                self.connecting = false;
                match answer {
                    Ok(info) => {
                        if self.settings.server != server {
                            self.settings.since = chrono::Utc::now().timestamp();
                        }
                        self.settings.server = server.clone();
                        self.settings.name = name;
                        self.typed_server = server;
                        self.save();
                        self.notice = (!info.rules.contains(&RULES)).then(|| "This server doesn't take runs of this version of the game.".to_owned());
                        self.info = Some(info);
                        self.show(self.mission);
                    }
                    Err(error) => self.notice = Some(error),
                }
            }
            Event::Uploaded(dir, server, answer) => {
                self.uploading = false;
                match answer {
                    Ok(run) => {
                        let before = Uploaded::of(&dir).map(|was| was.run.status);
                        let now = Uploaded { server, run };
                        if before != Some(now.run.status) {
                            log::info!("leaderboard: {}: {}", dir.display(), now.line());
                            news.push(News::Toast(now.line()));
                        }
                        // still waiting isn't worth another question right away
                        if now.run.status != Status::Pending || before.is_none() {
                            self.hurry();
                        }
                        let written = toml::to_string(&now).map_err(|error| error.to_string()).and_then(|text| std::fs::write(dir.join(UPLOAD), text).map_err(|error| error.to_string()));
                        if let Err(error) = written {
                            log::warn!("leaderboard: {error}");
                            self.next_look = Instant::now() + AGAIN;
                        }
                    }
                    Err(error) => {
                        log::warn!("leaderboard: {}: {error}", dir.display());
                        self.notice = Some(format!("A run couldn't be uploaded, it's tried again soon: {error}"));
                    }
                }
            }
            Event::Board(mission, board) => {
                if mission == self.mission {
                    self.loading = false;
                    self.board = Some(board);
                }
            }
            Event::Replay(title, got) => {
                self.fetching = None;
                match got {
                    Ok(dir) => news.push(News::Watch(dir, title)),
                    Err(error) => news.push(News::Toast(format!("The replay couldn't be fetched: {error}"))),
                }
            }
        }
    }
}
