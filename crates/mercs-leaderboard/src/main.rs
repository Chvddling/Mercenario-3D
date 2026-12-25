//! the program for hosts: `serve` runs the server, the rest looks after its boards

use std::path::{Path, PathBuf};

use mercs_leaderboard::server::{serve, Config, Server};

const USAGE: &str = "\
mercs-leaderboard - leaderboards for Resident Evil: The Mercenaries 3D runs

usage:
  mercs-leaderboard serve [--folder <folder>]
      runs the server. The folder (default: leaderboard) gets a
      leaderboard.toml with the settings on the first start.

  mercs-leaderboard remove <run id> [--folder <folder>]
  mercs-leaderboard ban <player> [--folder <folder>]
  mercs-leaderboard unban <player> [--folder <folder>]
";

fn main() {
    env_logger::Builder::from_env(env_logger::Env::default().default_filter_or("info")).init();
    if let Err(error) = run(std::env::args().skip(1).collect()) {
        eprintln!("mercs-leaderboard: {error}");
        std::process::exit(1);
    }
}

fn run(args: Vec<String>) -> Result<(), String> {
    let value = |name: &str| args.iter().position(|arg| arg == name).and_then(|at| args.get(at + 1)).cloned();
    let folder = PathBuf::from(value("--folder").unwrap_or_else(|| "leaderboard".into()));
    let what = || args.get(1).cloned().ok_or_else(|| USAGE.to_owned());
    match args.first().map(String::as_str) {
        Some("serve") => serve(&Server::open(&folder, config(&folder)?)?),
        Some("remove") => done(Server::open(&folder, config(&folder)?)?.remove(&what()?)?, "there's no such run"),
        Some(word @ ("ban" | "unban")) => done(Server::open(&folder, config(&folder)?)?.ban(&what()?, word == "ban")?, "there's no such player"),
        _ => {
            print!("{USAGE}");
            Ok(())
        }
    }
}

fn done(found: bool, otherwise: &str) -> Result<(), String> {
    if found { Ok(println!("done")) } else { Err(otherwise.into()) }
}

fn config(folder: &Path) -> Result<Config, String> {
    let path = folder.join("leaderboard.toml");
    match std::fs::read_to_string(&path) {
        Ok(text) => {
            toml::from_str(&text).map_err(|error| format!("{}: {error}", path.display()))
        }
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            let config = Config::default();
            std::fs::create_dir_all(folder).map_err(|error| format!("{}: {error}", folder.display()))?;
            std::fs::write(&path, toml::to_string(&config).map_err(|error| error.to_string())?).map_err(|error| format!("{}: {error}", path.display()))?;
            println!("made {}, the board's name is in it", path.display());
            Ok(config)
        }
        Err(error) => Err(format!("{}: {error}", path.display())),
    }
}
