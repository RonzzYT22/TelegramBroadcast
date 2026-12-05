use crate::models::{SendMode, UiStyle};

#[derive(Debug, PartialEq, Eq)]
pub enum Cmd {
    Broadcast {
        text: Option<String>,
        mode: Option<SendMode>,
        dry: bool,
    },
    Schedule {
        minutes: u64,
        text: Option<String>,
        mode: Option<SendMode>,
    },
    Jobs,
    DelJob(u32),
    Pause,
    Resume,
    Cancel {
        all: bool,
    },
    Status,
    Bl {
        target: Option<String>,
        reason: Option<String>,
        raw_args: Option<String>,
    },
    Unbl(Option<String>),
    ListBl(usize),
    BlReason {
        id: Option<i64>,
        reason: String,
    },
    ClearBlAuto,
    Sync,
    Groups(usize),
    History(usize),
    SetDelay(u64, u64),
    SetStyle(UiStyle),
    SetMode(SendMode),
    Help,
    Unknown,
}

pub fn parse_duration(s: &str) -> Option<u64> {
    let s = s.trim().to_lowercase();
    let idx = s.find(|c: char| !c.is_ascii_digit())?;
    let (num, unit) = s.split_at(idx);
    let n: u64 = num.parse().ok()?;
    if n == 0 {
        return None;
    }
    match unit {
        "m" => Some(n),
        "h" => n.checked_mul(60),
        _ => None,
    }
}

pub fn looks_like_explicit_target(s: &str) -> bool {
    let s = s.trim();
    s.starts_with('-')
        || s.starts_with('@')
        || s.starts_with("http://")
        || s.starts_with("https://")
        || s.starts_with("t.me/")
        || (!s.is_empty() && s.chars().all(|c| c.is_ascii_digit()))
}

fn strip_word<'a>(s: &'a str, word: &str) -> Option<&'a str> {
    let rest = s.strip_prefix(word)?;
    if rest.is_empty() || rest.starts_with(char::is_whitespace) {
        Some(rest.trim_start())
    } else {
        None
    }
}

#[cfg(test)]
pub fn parse(input: &str) -> Option<Cmd> {
    parse_with_body_offset(input).map(|(cmd, _)| cmd)
}

pub fn parse_with_body_offset(input: &str) -> Option<(Cmd, Option<usize>)> {
    let trimmed_end = input.trim_end();
    let trimmed = trimmed_end.trim_start();
    if !trimmed.starts_with('/') {
        return None;
    }
    let mut it = trimmed.splitn(2, char::is_whitespace);
    let head = it.next()?.trim_start_matches('/').to_lowercase();
    if head.is_empty() {
        return None;
    }
    let rest = it.next().unwrap_or("").trim();

    let mut body_offset = None;
    let cmd = match head.as_str() {
        "broadcast" => {
            let mut dry = false;
            let mut mode = None;
            let mut text = rest;
            loop {
                if !dry {
                    if let Some(r) = strip_word(text, "dry") {
                        dry = true;
                        text = r;
                        continue;
                    }
                }
                if mode.is_none() {
                    if let Some(r) = strip_word(text, "forward") {
                        mode = Some(SendMode::Forward);
                        text = r;
                        continue;
                    }
                    if let Some(r) = strip_word(text, "copy") {
                        mode = Some(SendMode::Copy);
                        text = r;
                        continue;
                    }
                }
                break;
            }
            let text_opt = (!text.is_empty()).then(|| {
                body_offset = Some(trimmed_end.len() - text.len());
                text.to_string()
            });
            Cmd::Broadcast {
                text: text_opt,
                mode,
                dry,
            }
        }
        "schedule" => {
            let mut p = rest.splitn(2, char::is_whitespace);
            let Some(dur_raw) = p.next().filter(|s| !s.is_empty()) else {
                return Some((Cmd::Unknown, None));
            };
            let Some(minutes) = parse_duration(dur_raw) else {
                return Some((Cmd::Unknown, None));
            };
            let mut tail = p.next().unwrap_or("").trim();
            let mut mode = None;
            if let Some(r) = strip_word(tail, "forward") {
                mode = Some(SendMode::Forward);
                tail = r;
            } else if let Some(r) = strip_word(tail, "copy") {
                mode = Some(SendMode::Copy);
                tail = r;
            }
            let text_opt = (!tail.is_empty()).then(|| {
                body_offset = Some(trimmed_end.len() - tail.len());
                tail.to_string()
            });
            Cmd::Schedule {
                minutes,
                text: text_opt,
                mode,
            }
        }
        "jobs" => Cmd::Jobs,
        "deljob" => match rest.parse::<u32>() {
            Ok(id) => Cmd::DelJob(id),
            Err(_) => Cmd::Unknown,
        },
        "pause" => Cmd::Pause,
        "resume" => Cmd::Resume,
        "cancel" => Cmd::Cancel {
            all: rest.eq_ignore_ascii_case("all"),
        },
        "status" => Cmd::Status,
        "bl" => {
            if rest.is_empty() {
                Cmd::Bl {
                    target: None,
                    reason: None,
                    raw_args: None,
                }
            } else {
                let mut p = rest.splitn(2, char::is_whitespace);
                let target = p.next().filter(|s| !s.is_empty()).map(String::from);
                let reason = p
                    .next()
                    .map(str::trim)
                    .filter(|s| !s.is_empty())
                    .map(String::from);
                Cmd::Bl {
                    target,
                    reason,
                    raw_args: Some(rest.to_string()),
                }
            }
        }
        "unbl" => {
            if rest.is_empty() {
                Cmd::Unbl(None)
            } else {
                Cmd::Unbl(Some(rest.to_string()))
            }
        }
        "listbl" => Cmd::ListBl(rest.parse::<usize>().ok().filter(|&n| n >= 1).unwrap_or(1)),
        "blreason" => {
            if rest.is_empty() {
                Cmd::Unknown
            } else {
                let mut p = rest.splitn(2, char::is_whitespace);
                let first = p.next().unwrap_or("");
                if let Ok(id) = first.parse::<i64>() {
                    let Some(reason) = p.next().map(str::trim).filter(|s| !s.is_empty()) else {
                        return Some((Cmd::Unknown, None));
                    };
                    Cmd::BlReason {
                        id: Some(id),
                        reason: reason.to_string(),
                    }
                } else {
                    Cmd::BlReason {
                        id: None,
                        reason: rest.to_string(),
                    }
                }
            }
        }
        "clearbl" => {
            if rest.eq_ignore_ascii_case("auto") {
                Cmd::ClearBlAuto
            } else {
                Cmd::Unknown
            }
        }
        "sync" => Cmd::Sync,
        "groups" => Cmd::Groups(rest.parse::<usize>().ok().filter(|&n| n >= 1).unwrap_or(1)),
        "history" => Cmd::History(rest.parse::<usize>().ok().filter(|&n| n >= 1).unwrap_or(5)),
        "set" => {
            let v: Vec<&str> = rest.split_whitespace().collect();
            if v.len() == 3 && v[0].eq_ignore_ascii_case("delay") {
                match (v[1].parse::<u64>(), v[2].parse::<u64>()) {
                    (Ok(min), Ok(max)) if min <= max => Cmd::SetDelay(min, max),
                    _ => Cmd::Unknown,
                }
            } else if v.len() == 2 && v[0].eq_ignore_ascii_case("style") {
                if v[1].eq_ignore_ascii_case("rich") {
                    Cmd::SetStyle(UiStyle::Rich)
                } else if v[1].eq_ignore_ascii_case("plain") {
                    Cmd::SetStyle(UiStyle::Plain)
                } else {
                    Cmd::Unknown
                }
            } else if v.len() == 2 && v[0].eq_ignore_ascii_case("mode") {
                if v[1].eq_ignore_ascii_case("copy") {
                    Cmd::SetMode(SendMode::Copy)
                } else if v[1].eq_ignore_ascii_case("forward") {
                    Cmd::SetMode(SendMode::Forward)
                } else {
                    Cmd::Unknown
                }
            } else {
                Cmd::Unknown
            }
        }
        "help" => Cmd::Help,
        _ => Cmd::Unknown,
    };

    Some((cmd, body_offset))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_durations() {
        assert_eq!(parse_duration("30m"), Some(30));
        assert_eq!(parse_duration("120m"), Some(120));
        assert_eq!(parse_duration("2h"), Some(120));
        assert_eq!(parse_duration("2H"), Some(120));
        assert_eq!(parse_duration("0m"), None);
        assert_eq!(parse_duration("10s"), None);
        assert_eq!(parse_duration("abc"), None);
    }

    #[test]
    fn ignores_non_commands() {
        assert_eq!(parse("halo semua"), None);
        assert_eq!(parse("   "), None);
        assert_eq!(parse("/"), None);
    }

    #[test]
    fn parses_broadcast_variants() {
        assert_eq!(
            parse("/broadcast"),
            Some(Cmd::Broadcast {
                text: None,
                mode: None,
                dry: false,
            })
        );
        assert_eq!(
            parse("/broadcast promo hari ini"),
            Some(Cmd::Broadcast {
                text: Some("promo hari ini".into()),
                mode: None,
                dry: false,
            })
        );
        assert_eq!(
            parse("/broadcast forward"),
            Some(Cmd::Broadcast {
                text: None,
                mode: Some(SendMode::Forward),
                dry: false,
            })
        );
        assert_eq!(
            parse("/broadcast dry forward pesan uji"),
            Some(Cmd::Broadcast {
                text: Some("pesan uji".into()),
                mode: Some(SendMode::Forward),
                dry: true,
            })
        );
        assert_eq!(
            parse("/broadcast dryrun pesan"),
            Some(Cmd::Broadcast {
                text: Some("dryrun pesan".into()),
                mode: None,
                dry: false,
            })
        );
    }

    #[test]
    fn parses_schedule_and_control() {
        assert_eq!(
            parse("/schedule 2h promo"),
            Some(Cmd::Schedule {
                minutes: 120,
                text: Some("promo".into()),
                mode: None,
            })
        );
        assert_eq!(
            parse("/schedule 45m forward"),
            Some(Cmd::Schedule {
                minutes: 45,
                text: None,
                mode: Some(SendMode::Forward),
            })
        );
        assert_eq!(parse("/jobs"), Some(Cmd::Jobs));
        assert_eq!(parse("/deljob 3"), Some(Cmd::DelJob(3)));
        assert_eq!(parse("/pause"), Some(Cmd::Pause));
        assert_eq!(parse("/resume"), Some(Cmd::Resume));
        assert_eq!(parse("/cancel"), Some(Cmd::Cancel { all: false }));
        assert_eq!(parse("/cancel all"), Some(Cmd::Cancel { all: true }));
        assert_eq!(parse("/status"), Some(Cmd::Status));
    }

    #[test]
    fn parses_blacklist_and_settings() {
        assert_eq!(
            parse("/bl @promo_a owner minta berhenti"),
            Some(Cmd::Bl {
                target: Some("@promo_a".into()),
                reason: Some("owner minta berhenti".into()),
                raw_args: Some("@promo_a owner minta berhenti".into()),
            })
        );
        assert_eq!(
            parse("/bl"),
            Some(Cmd::Bl {
                target: None,
                reason: None,
                raw_args: None,
            })
        );
        assert_eq!(parse("/unbl 12345"), Some(Cmd::Unbl(Some("12345".into()))));
        assert_eq!(parse("/unbl"), Some(Cmd::Unbl(None)));
        assert_eq!(parse("/listbl 2"), Some(Cmd::ListBl(2)));
        assert_eq!(
            parse("/blreason 12345 alasan baru"),
            Some(Cmd::BlReason {
                id: Some(12345),
                reason: "alasan baru".into(),
            })
        );
        assert_eq!(
            parse("/blreason spam iklan"),
            Some(Cmd::BlReason {
                id: None,
                reason: "spam iklan".into(),
            })
        );
        assert!(looks_like_explicit_target("-10012345"));
        assert!(looks_like_explicit_target("@grup_a"));
        assert!(looks_like_explicit_target("https://t.me/grup_a"));
        assert!(!looks_like_explicit_target("spam"));
        assert_eq!(parse("/clearbl auto"), Some(Cmd::ClearBlAuto));
        assert_eq!(parse("/clearbl manual"), Some(Cmd::Unknown));
        assert_eq!(parse("/set delay 3 7"), Some(Cmd::SetDelay(3, 7)));
        assert_eq!(parse("/set delay 10 3"), Some(Cmd::Unknown));
        assert_eq!(
            parse("/set style plain"),
            Some(Cmd::SetStyle(UiStyle::Plain))
        );
        assert_eq!(parse("/set style rich"), Some(Cmd::SetStyle(UiStyle::Rich)));
        assert_eq!(parse("/set style fancy"), Some(Cmd::Unknown));
        assert_eq!(parse("/set mode copy"), Some(Cmd::SetMode(SendMode::Copy)));
        assert_eq!(
            parse("/set mode forward"),
            Some(Cmd::SetMode(SendMode::Forward))
        );
        assert_eq!(parse("/set mode invalid"), Some(Cmd::Unknown));
    }

    #[test]
    fn tracks_body_byte_offset_for_entities() {
        let input = "  /broadcast dry  promo";
        let (cmd, offset) = parse_with_body_offset(input).unwrap();
        assert_eq!(
            cmd,
            Cmd::Broadcast {
                text: Some("promo".into()),
                mode: None,
                dry: true,
            }
        );
        let off = offset.unwrap();
        assert_eq!(&input[off..off + "promo".len()], "promo");

        let sched = "/schedule 30m 🔥 diskon";
        let (_, s_off) = parse_with_body_offset(sched).unwrap();
        let s_off = s_off.unwrap();
        assert_eq!(&sched[s_off..], "🔥 diskon");
    }

    #[test]
    fn parses_remaining_commands_and_invalid_inputs() {
        assert_eq!(parse("/sync"), Some(Cmd::Sync));
        assert_eq!(parse("/groups"), Some(Cmd::Groups(1)));
        assert_eq!(parse("/groups 3"), Some(Cmd::Groups(3)));
        assert_eq!(parse("/history"), Some(Cmd::History(5)));
        assert_eq!(parse("/history 10"), Some(Cmd::History(10)));
        assert_eq!(parse("/help"), Some(Cmd::Help));
        assert_eq!(parse("/blreason"), Some(Cmd::Unknown));
        assert_eq!(parse("/deljob abc"), Some(Cmd::Unknown));
        assert_eq!(parse("/schedule"), Some(Cmd::Unknown));
        assert_eq!(parse("/schedule 0m teks"), Some(Cmd::Unknown));
        assert_eq!(parse("/blreason 123"), Some(Cmd::Unknown));
        assert_eq!(parse("/tidakada"), Some(Cmd::Unknown));
    }
}
