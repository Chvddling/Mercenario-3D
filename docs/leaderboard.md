# Leaderboards for The Mercenaries 3D

Anyone can host a leaderboard. This page is for hosts, and for anyone writing their own server or website.

## The rules

1. **The numbers come from the replay.** A run is uploaded with its replay. A checker plays that replay in the game and
   reads the score, time and enemies routed itself. What the player's game claimed never reaches the board.
2. **One entry per mission and character.** A player can have several entries on a mission with different characters.
   Costumes are the same character. Loadouts are only shown: another loadout changes the entry only with a better run.
3. **The higher score wins.** With the same score, the shorter match does.
4. **Matches start as the game starts them**: the game's own program, 1000 health, no points, the mission's own time.
   A changed health, score, time or program is turned down, and so is a replay that doesn't play out as it was recorded.
5. **60 fps, alone.** Controls, aiming, field of view, mouse and keyboard are the player's choice, and shown.

What this can't tell: whether a person played. Replays on the board can be watched by everyone, and the host can take
runs down. Weapon and enemy values changed in memory *before* a match starts aren't looked for yet.

## Hosting

You need the `mercs-leaderboard` program (from this project's builds, or `cargo build --release -p mercs-leaderboard`).

### 1. The server

    mercs-leaderboard serve

The first start makes a `leaderboard` folder with `leaderboard.toml` in it: the board's name, the address it listens at
(port 8733), and the checker's key. Everything is in that folder, so backing it up is copying it.

The server never needs the game. Put it behind something that does HTTPS, or players' keys travel in the open. With
[Caddy](https://caddyserver.com) that's one line:

    caddy reverse-proxy --from runs.example.com --to localhost:8733

Players then put `runs.example.com` in F2 > Leaderboard.

### 2. The checker

    mercs-leaderboard check --server https://runs.example.com --key <checker_key> \
        --zakuro <the zakuro program> --game <your game file>

It can run on another computer, and more than one can run. It needs:

- **your own copy of the game**, the same version the players have. Neither it nor code recompiled from it is part of
  this project, and don't pass them on.
- the same build of Zakuro as the players, and this project's `code.ips` in
  `<Zakuro's data folder>/mods/0004000000035900/`.
- code recompiled from your copy, found by itself or given with `--recompiled`. It works without, but slowly.

A check takes about as long as the match or less. Nothing is drawn, so it needs no graphics card.

### Looking after it

    mercs-leaderboard remove <run id>     takes a run off the board
    mercs-leaderboard ban <player>        hides a player's runs and takes no more
    mercs-leaderboard unban <player>

`rules` in `leaderboard.toml` lists the versions of how matches play out that the server takes. When an update to the
game's patches makes older replays play another way the number goes up; runs already on the board stay.

## The API

Everything is JSON under `/api/v1`, but replays, which are files. Errors are `{"error": "..."}` with a fitting status.
A player is a key of 64 hex digits, sent as `Authorization: Bearer <key>`. The game makes another key for each server.

| Request | Who | What |
|---|---|---|
| `GET /info` | anyone | `{name, api, rules}` |
| `GET /boards/{mission}` | anyone | `{mission, entries: [...]}`, best first, at most 500 |
| `GET /runs/{id}` | anyone | `{id, status, reason?, run?}` |
| `GET /runs/{id}/replay` | anyone, for runs on the board | the replay file |
| `PUT /me` | player | `{name}`: sets the name, 1 to 20 letters, one player each |
| `POST /runs` | player | the replay file; `202` with the run's status, or `200` when it's known or no better |
| `POST /check/next` | checker | the next run to check, `{id}`, or `null` |
| `POST /check/{id}` | checker | an outcome, below |

`mission` is `(level - 1) * 256 + (number - 1)`; level 6 is EX. So 4-1 is 768 and EX-2 is 1281.

`status` is `pending`, `valid`, `beaten` (by a better run of the player's), `rejected`, `not_better` or `removed`.

An entry of a board:

    {
      "rank": 1, "id": "10fc585a09df25e3", "player": "Chuddling", "uploaded": 1798134380,
      "mission": 768, "stage": 6, "character": "Rebecca", "costume": true,
      "score": 50000, "seconds": 125.01, "routed": 42, "max_combo": 12,
      "weapon_set": 4, "skills": [[24, 2], [17, 2], [-1, 0]],
      "setup": ["Type B", "RE5 aiming", "FOV 49"]
    }

`stage`, `costume`, `max_combo`, `weapon_set`, `skills` (number and level, both from 0, -1 for none) and `setup` are
for showing only. The skills' and stages' names are in `crates/mercs-leaderboard/src/lib.rs` and
`crates/zakuro/src/mercs3d_replay.rs`.

An outcome is one of:

    {"outcome": "valid", "run": {...}}
    {"outcome": "rejected", "reason": "the score was changed"}
    {"outcome": "failed", "reason": "it couldn't be checked"}

A failed check is tried again, up to three times. `zakuro <game> --check-replay <replay folder>` prints that line, so
another checker can use it.

A replay file is `MERCSRPL`, a version (u32), then zlib data: for each file its name's length (u16), name, size (u64)
and bytes, all little endian. See `crates/mercs-leaderboard/src/pack.rs`.
