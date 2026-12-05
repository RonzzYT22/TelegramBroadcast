use crate::models::{BlSource, BlacklistEntry, BlacklistFile, GroupEntry, GroupsFile};
use crate::storage::JsonStore;
use anyhow::{bail, Context, Result};
use chrono::{DateTime, Utc};
use grammers_client::peer::Peer;
use grammers_client::Client;
use grammers_session::types::{PeerAuth, PeerId, PeerRef};
use grammers_tl_types as tl;

pub const PAGE_SIZE: usize = 20;

pub fn encode_peer_ref(peer_ref: PeerRef) -> Result<String> {
    let dialog_id = peer_ref
        .id
        .bot_api_dialog_id()
        .context("PeerId tidak memiliki bot_api_dialog_id")?;
    let auth_hash = peer_ref.auth.hash();
    let mut bytes = [0u8; 16];
    bytes[..8].copy_from_slice(&dialog_id.to_le_bytes());
    bytes[8..].copy_from_slice(&auth_hash.to_le_bytes());
    let mut out = String::with_capacity(32);
    for b in bytes {
        out.push_str(&format!("{b:02x}"));
    }
    Ok(out)
}

pub fn decode_peer_ref(hex_str: &str) -> Result<PeerRef> {
    let s = hex_str.trim();
    if s.len() != 32 || !s.is_ascii() {
        bail!("format packed PeerRef tidak valid");
    }
    let mut bytes = [0u8; 16];
    for (i, chunk) in s.as_bytes().as_chunks::<2>().0.iter().enumerate() {
        let pair = std::str::from_utf8(chunk)?;
        bytes[i] = u8::from_str_radix(pair, 16).context("hex packed PeerRef tidak valid")?;
    }
    let mut id_bytes = [0u8; 8];
    let mut auth_bytes = [0u8; 8];
    id_bytes.copy_from_slice(&bytes[..8]);
    auth_bytes.copy_from_slice(&bytes[8..]);

    let dialog_id = i64::from_le_bytes(id_bytes);
    let auth_hash = i64::from_le_bytes(auth_bytes);
    let peer_id = PeerId::from_bot_api_dialog_id(dialog_id)
        .context("bot_api_dialog_id di packed PeerRef di luar jangkauan")?;
    Ok(PeerRef {
        id: peer_id,
        auth: PeerAuth::from_hash(auth_hash),
    })
}

fn group_members_count(raw: &tl::enums::Chat) -> Option<i32> {
    match raw {
        tl::enums::Chat::Chat(c) => Some(c.participants_count),
        tl::enums::Chat::Channel(c) => c.participants_count,
        _ => None,
    }
}

pub async fn sync_groups(client: &Client, store: &JsonStore<GroupsFile>) -> Result<(usize, usize)> {
    let mut found = Vec::new();
    let mut dialogs = client.iter_dialogs();

    while let Some(dialog) = dialogs.next().await? {
        let peer = dialog.peer();
        let (kind, title, username, members) = match peer {
            Peer::Group(g) => {
                let kind = if g.is_megagroup() {
                    "supergroup"
                } else {
                    "group"
                };
                (
                    kind,
                    g.title().unwrap_or("(tanpa nama)").to_string(),
                    g.username().map(String::from),
                    group_members_count(&g.raw),
                )
            }
            Peer::Channel(c) => (
                "channel",
                c.title().to_string(),
                c.username().map(String::from),
                c.raw.participants_count,
            ),
            Peer::User(_) | Peer::Community(_) => continue,
        };

        let Some(id) = peer.id().bot_api_dialog_id() else {
            continue;
        };
        let peer_ref = match peer.to_ref().await {
            Ok(Some(r)) => r,
            _ => peer.id().to_ambient_ref(),
        };
        let packed = encode_peer_ref(peer_ref)?;

        found.push(GroupEntry {
            id,
            title,
            username,
            kind: kind.to_string(),
            packed,
            members,
            active: true,
        });
    }

    let synced_total = found.len();
    let broadcast_targets = found.iter().filter(|g| g.kind != "channel").count();

    store
        .update(|f| {
            for old in f.groups.iter_mut() {
                old.active = found.iter().any(|n| n.id == old.id);
            }
            for n in found {
                match f.groups.iter_mut().find(|o| o.id == n.id) {
                    Some(o) => *o = n,
                    None => f.groups.push(n),
                }
            }
            f.synced_at = Some(Utc::now());
        })
        .await?;

    Ok((synced_total, broadcast_targets))
}

#[derive(Debug, PartialEq, Eq)]
pub enum TargetQuery {
    Id(i64),
    ChannelBareId(i64),
    Username(String),
    UnsupportedInvite,
}

pub fn parse_target_query(raw: &str) -> Option<TargetQuery> {
    let s = raw.trim();
    if s.is_empty() {
        return None;
    }

    if let Ok(id) = s.parse::<i64>() {
        return Some(TargetQuery::Id(id));
    }

    if let Some(rest) = s.strip_prefix('@') {
        let u = rest.trim().to_lowercase();
        if !u.is_empty() {
            return Some(TargetQuery::Username(u));
        }
        return None;
    }

    let lower = s.to_lowercase();
    let after_host = lower
        .strip_prefix("https://t.me/")
        .or_else(|| lower.strip_prefix("http://t.me/"))
        .or_else(|| lower.strip_prefix("t.me/"))
        .or_else(|| lower.strip_prefix("https://telegram.me/"))
        .or_else(|| lower.strip_prefix("http://telegram.me/"))
        .or_else(|| lower.strip_prefix("telegram.me/"));

    if let Some(path) = after_host {
        let path = path.trim_start_matches('/');
        if path.starts_with('+') || path.starts_with("joinchat/") {
            return Some(TargetQuery::UnsupportedInvite);
        }
        if let Some(c_rest) = path.strip_prefix("c/") {
            let num_part = c_rest.split('/').next().unwrap_or("");
            if let Ok(bare_id) = num_part.parse::<i64>() {
                return Some(TargetQuery::ChannelBareId(bare_id));
            }
            return None;
        }
        let username = path.split(['/', '?']).next().unwrap_or("").trim();
        if !username.is_empty() {
            return Some(TargetQuery::Username(username.to_string()));
        }
        return None;
    }

    None
}

pub fn resolve_group<'a>(groups: &'a [GroupEntry], raw: &str) -> Result<Option<&'a GroupEntry>> {
    let Some(query) = parse_target_query(raw) else {
        return Ok(None);
    };

    match query {
        TargetQuery::UnsupportedInvite => {
            bail!("link invite privat (t.me/+...) tidak bisa di-resolve; gunakan ID atau @username")
        }
        TargetQuery::Id(n) => Ok(groups
            .iter()
            .find(|g| g.id == n || (n > 0 && (g.id == -n || g.id == -(1_000_000_000_000 + n))))),
        TargetQuery::ChannelBareId(bare) => {
            let full_id = -(1_000_000_000_000 + bare);
            Ok(groups.iter().find(|g| g.id == full_id || g.id == bare))
        }
        TargetQuery::Username(uname) => Ok(groups.iter().find(|g| {
            g.username
                .as_deref()
                .is_some_and(|u| u.eq_ignore_ascii_case(&uname))
        })),
    }
}

pub fn add_blacklist_entry(
    file: &mut BlacklistFile,
    group_id: i64,
    title: String,
    reason: String,
    source: BlSource,
    now: DateTime<Utc>,
) -> bool {
    if file.entries.iter().any(|e| e.group_id == group_id) {
        return false;
    }
    file.entries.push(BlacklistEntry {
        group_id,
        title,
        reason,
        source,
        added_at: now,
    });
    true
}

pub fn remove_blacklist_entry(file: &mut BlacklistFile, group_id: i64) -> Option<BlacklistEntry> {
    let idx = file.entries.iter().position(|e| e.group_id == group_id)?;
    Some(file.entries.remove(idx))
}

pub fn update_blacklist_reason(file: &mut BlacklistFile, group_id: i64, reason: String) -> bool {
    let Some(entry) = file.entries.iter_mut().find(|e| e.group_id == group_id) else {
        return false;
    };
    entry.reason = reason;
    true
}

pub fn clear_auto_blacklist(file: &mut BlacklistFile) -> usize {
    let before = file.entries.len();
    file.entries.retain(|e| e.source != BlSource::Auto);
    before - file.entries.len()
}

pub fn paginate<T>(items: &[T], requested_page: usize, per_page: usize) -> (usize, usize, &[T]) {
    if items.is_empty() || per_page == 0 {
        return (1, 1, &[]);
    }
    let total_pages = items.len().div_ceil(per_page);
    let page = requested_page.clamp(1, total_pages);
    let start = (page - 1) * per_page;
    let end = (start + per_page).min(items.len());
    (page, total_pages, &items[start..end])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_groups() -> Vec<GroupEntry> {
        vec![
            GroupEntry {
                id: -1001234567890,
                title: "Grup Promo A".into(),
                username: Some("promo_a".into()),
                kind: "supergroup".into(),
                packed: "0".repeat(32),
                members: Some(500),
                active: true,
            },
            GroupEntry {
                id: -987654321,
                title: "Grup Kecil B".into(),
                username: None,
                kind: "group".into(),
                packed: "0".repeat(32),
                members: Some(25),
                active: true,
            },
        ]
    }

    #[test]
    fn encodes_and_decodes_peer_ref() {
        let peer_ref = PeerRef {
            id: PeerId::channel(1234567890).unwrap(),
            auth: PeerAuth::from_hash(-9182736455647382910),
        };
        let encoded = encode_peer_ref(peer_ref).unwrap();
        assert_eq!(encoded.len(), 32);
        let decoded = decode_peer_ref(&encoded).unwrap();
        assert_eq!(decoded, peer_ref);

        let chat_ref = PeerRef {
            id: PeerId::chat(555666).unwrap(),
            auth: PeerAuth::default(),
        };
        let encoded_chat = encode_peer_ref(chat_ref).unwrap();
        assert_eq!(decode_peer_ref(&encoded_chat).unwrap(), chat_ref);
    }

    #[test]
    fn rejects_invalid_packed_hex() {
        assert!(decode_peer_ref("abcd").is_err());
        assert!(decode_peer_ref(&"z".repeat(32)).is_err());
    }

    #[test]
    fn resolves_target_by_id_username_and_link() {
        let groups = sample_groups();

        assert_eq!(
            resolve_group(&groups, "-1001234567890")
                .unwrap()
                .unwrap()
                .id,
            -1001234567890
        );
        assert_eq!(
            resolve_group(&groups, "1234567890").unwrap().unwrap().id,
            -1001234567890
        );
        assert_eq!(
            resolve_group(&groups, "987654321").unwrap().unwrap().id,
            -987654321
        );
        assert_eq!(
            resolve_group(&groups, "@Promo_A").unwrap().unwrap().id,
            -1001234567890
        );
        assert_eq!(
            resolve_group(&groups, "https://t.me/promo_a")
                .unwrap()
                .unwrap()
                .id,
            -1001234567890
        );
        assert_eq!(
            resolve_group(&groups, "https://t.me/c/1234567890/42")
                .unwrap()
                .unwrap()
                .id,
            -1001234567890
        );
        assert!(resolve_group(&groups, "@tidak_ada").unwrap().is_none());
        assert!(resolve_group(&groups, "https://t.me/+abcdef").is_err());
    }

    #[test]
    fn blacklist_add_remove_reason_and_clear_auto() {
        let mut bl = BlacklistFile::default();
        let now = Utc::now();

        assert!(add_blacklist_entry(
            &mut bl,
            -1001,
            "Grup 1".into(),
            "manual test".into(),
            BlSource::Manual,
            now
        ));
        assert!(!add_blacklist_entry(
            &mut bl,
            -1001,
            "Grup 1".into(),
            "duplikat".into(),
            BlSource::Manual,
            now
        ));
        assert!(add_blacklist_entry(
            &mut bl,
            -1002,
            "Grup 2".into(),
            "CHAT_WRITE_FORBIDDEN".into(),
            BlSource::Auto,
            now
        ));
        assert_eq!(bl.entries.len(), 2);

        assert!(update_blacklist_reason(
            &mut bl,
            -1001,
            "alasan baru".into()
        ));
        assert_eq!(bl.entries[0].reason, "alasan baru");
        assert!(!update_blacklist_reason(&mut bl, -9999, "x".into()));

        assert_eq!(clear_auto_blacklist(&mut bl), 1);
        assert_eq!(bl.entries.len(), 1);
        assert_eq!(bl.entries[0].group_id, -1001);

        let removed = remove_blacklist_entry(&mut bl, -1001).unwrap();
        assert_eq!(removed.group_id, -1001);
        assert!(remove_blacklist_entry(&mut bl, -1001).is_none());
    }

    #[test]
    fn paginates_safely() {
        let items: Vec<usize> = (1..=45).collect();
        let (p1, total, slice1) = paginate(&items, 1, 20);
        assert_eq!((p1, total, slice1.len()), (1, 3, 20));

        let (p3, _, slice3) = paginate(&items, 3, 20);
        assert_eq!((p3, slice3), (3, &[41, 42, 43, 44, 45][..]));

        let (p_over, _, slice_over) = paginate(&items, 99, 20);
        assert_eq!((p_over, slice_over.len()), (3, 5));

        let (p_zero, _, _) = paginate(&items, 0, 20);
        assert_eq!(p_zero, 1);

        let empty: Vec<usize> = vec![];
        assert_eq!(paginate(&empty, 1, 20), (1, 1, &[][..]));
    }
}
