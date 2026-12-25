//! the one check a run goes thru: its score climbs as a match's does, w/o a jump
//!
//! A replay's checks.txt has a line a second: the clocks, the score, where the player is, what the running combo is
//! worth. The combo's points move to the score when it ends, so score and combo together only climb by the enemies
//! routed that second. What's left on the clock is paid at the end, 1000 points a second.

/// a kill is worth some hundred points and up to 1000 for its combo: this leaves room for a crowd in one blast
pub const MOST_A_SECOND: u32 = 30_000;

const CHECK_EVERY: u64 = 60;

struct Line {
    /// none for the last one, what the match ended on
    frame: Option<u64>,
    points: u64,
    left: Option<f32>,
}

fn line(text: &str) -> Option<Option<Line>> {
    let (frame, rest) = text.split_once(": ")?;
    let frame = if frame == "end" { None } else { Some(frame.parse().ok()?) };
    let words: Vec<&str> = rest.split_whitespace().collect();
    let points = |score: &str, combo: &str| Some(score.parse::<u32>().ok()? as u64 + combo.parse::<u32>().ok()? as u64);
    Some(match words.as_slice() {
        // nothing to be told that moment
        ["-"] => None,
        ["-", score, combo] => Some(Line { frame, points: points(score, combo)?, left: None }),
        [_, left, score, _, _, _, combo] => Some(Line { frame, points: points(score, combo)?, left: Some(left.parse().ok()?) }),
        _ => return None,
    })
}

/// what's wrong w/ the way to a score, none when it's fine. `most`: the points a second may bring
pub fn jump(checks: &str, score: u32, most: u32) -> Option<String> {
    let mut lines: Vec<Line> = Vec::new();
    for text in checks.lines() {
        match line(text) {
            Some(Some(line)) => lines.push(line),
            Some(None) => {}
            None => return Some("the replay's score can't be read".into()),
        }
    }
    if lines.last().is_none_or(|last| last.frame.is_some() || last.points != u64::from(score)) {
        return Some("the score isn't the one the match ended on".into());
    }
    // the match is decided once the clock stands for good, only then is the time left paid
    let clocks: Vec<(usize, f32)> = lines.iter().enumerate().filter_map(|(index, line)| Some((index, line.left?))).collect();
    let decided = clocks.windows(2).rev().find(|pair| pair[0].1 != pair[1].1).map_or(0, |pair| pair[1].0);
    let mut bonus = clocks.last().map_or(0, |(_, left)| left.max(0.0).ceil() as u64 * 1000);
    let (mut frame, mut points) = (0, 0);
    for (index, line) in lines.iter().enumerate() {
        let at = line.frame.unwrap_or(frame);
        let allowed = u64::from(most) * at.saturating_sub(frame).div_ceil(CHECK_EVERY).max(1);
        let gained = line.points.saturating_sub(points);
        if gained > allowed {
            let beyond = gained - allowed;
            if index < decided || beyond > bonus {
                return Some(format!("the score jumps by {gained} points at {}:{:02}", at / 3600, at / 60 % 60));
            }
            bonus -= beyond;
        }
        (frame, points) = (at, line.points);
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;

    /// a match of a minute, 1400 points every other second in one long combo, ended w/ 40 seconds left
    pub fn checks() -> (String, u32) {
        let (mut text, mut score, mut combo) = (String::new(), 0, 0);
        for second in 1..=60u32 {
            if second % 2 == 0 {
                score += 400;
                combo += 1000;
            }
            text += &format!("{}: {second}.5 {}.0 {score} 1.5 0.0 -2.5 {combo}\n", second * 60, 100 - second);
        }
        text += &format!("3660: 61.5 40.0 {} 1.5 0.0 -2.5 0\n3720: -\n3780: - {} 0\nend: - {} 0\n", score + combo, score + combo + 40_000, score + combo + 40_000);
        (text, score + combo + 40_000)
    }

    #[test]
    fn an_honest_match_is_fine() {
        // the combo paid at once and the time left are no jumps
        let (checks, score) = checks();
        assert_eq!((score, jump(&checks, score, MOST_A_SECOND)), (82_000, None));
    }

    #[test]
    fn an_edited_score_jumps() {
        let (checks, score) = checks();
        // in the middle of the match
        let edited: String = checks
            .lines()
            .enumerate()
            .map(|(index, line)| {
                let mut words: Vec<String> = line.split(' ').map(str::to_owned).collect();
                let at = if words.len() == 8 { 3 } else { 2 };
                if index >= 29 && words.len() > 2 {
                    words[at] = (words[at].parse::<u32>().unwrap() + 60_000).to_string();
                }
                words.join(" ") + "\n"
            })
            .collect();
        assert_eq!(jump(&edited, score + 60_000, MOST_A_SECOND).as_deref(), Some("the score jumps by 61400 points at 0:30"));
        // once it's over: more than the time left gives
        let edited = checks.replace(&format!("- {score} 0"), "- 999999 0");
        assert!(jump(&edited, 999_999, MOST_A_SECOND).unwrap().starts_with("the score jumps"));
        // in the replay's own file
        assert_eq!(jump(&checks, score + 1, MOST_A_SECOND).as_deref(), Some("the score isn't the one the match ended on"));
        assert!(jump("", 0, MOST_A_SECOND).is_some());
        assert!(jump("60: what\n", 0, MOST_A_SECOND).is_some());
    }
}
