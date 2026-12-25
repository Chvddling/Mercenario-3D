# Leaderboards for The Mercenaries 3D

Anyone can host a leaderboard. This page is for hosts, and for anyone writing their own server or website.

## The rules

1. **A run goes up with its replay**, for everyone to watch from the board. A replay plays the same on every PC.
2. **The score has to climb like a match's score does.** A run whose score jumps is turned down by the server. That's the
   only check it makes.
3. **Everything else is for people to see.** Changed health, damage, weapons or time show when the replay is watched, and
   so does a match that isn't the one recorded ("Not the match recorded since..."). The host can take such a run down.
4. **One entry per mission and character.** A player can have several entries on a mission with different characters.
   Costumes are the same character. Loadouts are only shown: another loadout changes the entry only with a better run.
5. **The higher score wins.** With the same score, the shorter match does.

## Hosting

You need the `mercs-leaderboard` program (from this project's builds, or `cargo build --release -p mercs-leaderboard`).
It doesn't need the game.

    mercs-leaderboard serve

The first start makes a `leaderboard` folder with `leaderboard.toml` in it: the board's name, the address it listens at
(port 8733), and `most_points_a_second`, what counts as a jump (30000). The best single second in an ordinary match is
around 3000, and the points of a combo and of the time left are told apart from a jump. Everything is in that folder, so
backing it up is copying it.

Put it behind something that does HTTPS, or players' keys travel in the open. With [Caddy](https://caddyserver.com)
that's one line:

    caddy reverse-proxy --from runs.example.com --to localhost:8733

Players then put `runs.example.com` in F2 > Leaderboard.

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
| `POST /runs` | player | the replay file; `201` with the run when it's on the board, or `200` with its status when it's known, no better or turned down |

`mission` is `(level - 1) * 256 + (number - 1)`; level 6 is EX. So 4-1 is 768 and EX-2 is 1281.

`status` is `valid`, `beaten` (by a better run of the player's), `rejected`, `not_better` or `removed`.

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

A replay file is `MERCSRPL`, a version (u32), then zlib data: for each file its name's length (u16), name, size (u64)
and bytes, all little endian. See `crates/mercs-leaderboard/src/pack.rs`. Its `checks.txt` has the match every
second, `frame: elapsed time_left score x y z combo_points`, `frame: - score combo_points` on the results, and `end: - score 0`
last; `crates/mercs-leaderboard/src/score.rs` is the check.

`zakuro <game> --check-replay <replay folder>` plays a replay without a window and tells whether it's the match that was
recorded, for a host who'd rather not watch. It needs your own copy of the game.
