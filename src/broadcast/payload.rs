use crate::groups::decode_peer_ref;
use crate::models::{GroupEntry, SendMode};
use anyhow::{anyhow, Result};
use grammers_client::media::{InputMedia, Media};
use grammers_client::message::{InputMessage, Message};
use grammers_client::{Client, InvocationError};
use grammers_session::types::{PeerId, PeerRef};
use grammers_tl_types::{self as tl, Deserializable, Serializable};

const MAX_ALBUM_SPAN: i32 = 9;

pub enum Payload {
    Text {
        text: String,
        entities: Vec<tl::enums::MessageEntity>,
    },
    Source {
        msg: Box<Message>,
        from: PeerRef,
        caption_override: Option<(String, Vec<tl::enums::MessageEntity>)>,
    },
    Album {
        msgs: Vec<Message>,
        from: PeerRef,
    },
}

fn entity_span_mut(entity: &mut tl::enums::MessageEntity) -> (&mut i32, &mut i32) {
    use tl::enums::MessageEntity as ME;
    match entity {
        ME::Unknown(e) => (&mut e.offset, &mut e.length),
        ME::Mention(e) => (&mut e.offset, &mut e.length),
        ME::Hashtag(e) => (&mut e.offset, &mut e.length),
        ME::BotCommand(e) => (&mut e.offset, &mut e.length),
        ME::Url(e) => (&mut e.offset, &mut e.length),
        ME::Email(e) => (&mut e.offset, &mut e.length),
        ME::Bold(e) => (&mut e.offset, &mut e.length),
        ME::Italic(e) => (&mut e.offset, &mut e.length),
        ME::Code(e) => (&mut e.offset, &mut e.length),
        ME::Pre(e) => (&mut e.offset, &mut e.length),
        ME::TextUrl(e) => (&mut e.offset, &mut e.length),
        ME::MentionName(e) => (&mut e.offset, &mut e.length),
        ME::InputMessageEntityMentionName(e) => (&mut e.offset, &mut e.length),
        ME::Phone(e) => (&mut e.offset, &mut e.length),
        ME::Cashtag(e) => (&mut e.offset, &mut e.length),
        ME::Underline(e) => (&mut e.offset, &mut e.length),
        ME::Strike(e) => (&mut e.offset, &mut e.length),
        ME::BankCard(e) => (&mut e.offset, &mut e.length),
        ME::Spoiler(e) => (&mut e.offset, &mut e.length),
        ME::CustomEmoji(e) => (&mut e.offset, &mut e.length),
        ME::Blockquote(e) => (&mut e.offset, &mut e.length),
        ME::FormattedDate(e) => (&mut e.offset, &mut e.length),
        ME::DiffInsert(e) => (&mut e.offset, &mut e.length),
        ME::DiffReplace(e) => (&mut e.offset, &mut e.length),
        ME::DiffDelete(e) => (&mut e.offset, &mut e.length),
        ME::TonAddress(e) => (&mut e.offset, &mut e.length),
    }
}

pub fn slice_entities(
    full_text: &str,
    body_start_byte: usize,
    body_text: &str,
    entities: Option<&Vec<tl::enums::MessageEntity>>,
) -> Vec<tl::enums::MessageEntity> {
    let Some(list) = entities else {
        return Vec::new();
    };
    let clamped_start = body_start_byte.min(full_text.len());
    let prefix_utf16 = full_text[..clamped_start].encode_utf16().count() as i32;
    let body_utf16 = body_text.encode_utf16().count() as i32;
    if body_utf16 <= 0 {
        return Vec::new();
    }

    let mut out = Vec::new();
    for ent in list {
        let mut cloned = ent.clone();
        let (offset, length) = entity_span_mut(&mut cloned);
        let orig_start = *offset;
        let orig_end = orig_start.saturating_add(*length);
        let new_start = orig_start.saturating_sub(prefix_utf16).max(0);
        let new_end = orig_end.saturating_sub(prefix_utf16).min(body_utf16);
        if new_end > new_start {
            *offset = new_start;
            *length = new_end - new_start;
            out.push(cloned);
        }
    }
    out
}

pub fn encode_entities(entities: &[tl::enums::MessageEntity]) -> Vec<Vec<u8>> {
    entities.iter().map(|e| e.to_bytes()).collect()
}

pub fn decode_entities(raw: &[Vec<u8>]) -> Vec<tl::enums::MessageEntity> {
    raw.iter()
        .filter_map(|bytes| tl::enums::MessageEntity::from_bytes(bytes).ok())
        .collect()
}

pub fn has_direct_media(msg: &Message) -> bool {
    matches!(
        msg.media(),
        Some(
            Media::Photo(_)
                | Media::Document(_)
                | Media::Sticker(_)
                | Media::Contact(_)
                | Media::Poll(_)
                | Media::Geo(_)
                | Media::Dice(_)
                | Media::Venue(_)
                | Media::GeoLive(_)
        )
    )
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SendOutcome {
    Sent,
    SentFallbackForward,
}

enum CopyPlan {
    TextOnly { link_preview: bool },
    WithMedia(Box<tl::enums::InputMedia>),
    FallbackForward,
}

fn plan_copy(msg: &Message) -> CopyPlan {
    let raw_media = match &msg.raw {
        tl::enums::Message::Message(m) => m.media.as_ref(),
        _ => None,
    };

    match raw_media {
        None | Some(tl::enums::MessageMedia::Empty) => CopyPlan::TextOnly {
            link_preview: false,
        },
        Some(tl::enums::MessageMedia::WebPage(_)) => CopyPlan::TextOnly { link_preview: true },
        Some(_) => match msg.media() {
            Some(Media::WebPage(_)) => CopyPlan::TextOnly { link_preview: true },
            Some(media) => match media.to_raw_input_media() {
                Some(input_media) => CopyPlan::WithMedia(Box::new(input_media)),
                None => CopyPlan::FallbackForward,
            },
            None => CopyPlan::FallbackForward,
        },
    }
}

pub fn album_candidate_ids(anchor_id: i32) -> Vec<i32> {
    let start = anchor_id.saturating_sub(MAX_ALBUM_SPAN).max(1);
    let end = anchor_id.saturating_add(MAX_ALBUM_SPAN);
    (start..=end).collect()
}

pub fn select_album_ids(
    anchor_id: i32,
    anchor_grouped_id: i64,
    candidates: &[(i32, Option<i64>)],
) -> Vec<i32> {
    let mut ids: Vec<i32> = candidates
        .iter()
        .filter(|(_, gid)| *gid == Some(anchor_grouped_id))
        .map(|(id, _)| *id)
        .collect();
    ids.sort_unstable();
    ids.dedup();
    if ids.is_empty() {
        vec![anchor_id]
    } else {
        ids
    }
}

pub async fn resolve_album_messages(
    client: &Client,
    from: PeerRef,
    anchor: Message,
) -> Result<Vec<Message>> {
    let Some(gid) = anchor.grouped_id() else {
        return Ok(vec![anchor]);
    };

    let candidate_ids = album_candidate_ids(anchor.id());
    let fetched: Vec<Message> = client
        .get_messages_by_id(from, &candidate_ids)
        .await?
        .into_iter()
        .flatten()
        .collect();

    let pairs: Vec<(i32, Option<i64>)> = fetched.iter().map(|m| (m.id(), m.grouped_id())).collect();
    let selected_ids = select_album_ids(anchor.id(), gid, &pairs);
    let mut items = Vec::with_capacity(selected_ids.len());
    for id in selected_ids {
        if let Some(m) = fetched.iter().find(|m| m.id() == id) {
            items.push(m.clone());
        }
    }

    if items.len() >= 2 {
        Ok(items)
    } else {
        Ok(vec![anchor])
    }
}

pub async fn send_payload(
    client: &Client,
    target: PeerRef,
    payload: &Payload,
    mode: SendMode,
) -> Result<SendOutcome, InvocationError> {
    match payload {
        Payload::Text { text, entities } => {
            let mut input = InputMessage::new().text(text.clone());
            if !entities.is_empty() {
                input = input.fmt_entities(entities.clone());
            }
            client.send_message(target, input).await?;
            Ok(SendOutcome::Sent)
        }
        Payload::Source {
            msg,
            from,
            caption_override,
        } => match mode {
            SendMode::Forward => {
                client.forward_messages(target, &[msg.id()], *from).await?;
                Ok(SendOutcome::Sent)
            }
            SendMode::Copy => {
                let (text, entities) = match caption_override {
                    Some((cap, ents)) => (cap.clone(), (!ents.is_empty()).then(|| ents.clone())),
                    None => (msg.text().to_string(), msg.fmt_entities().cloned()),
                };
                match plan_copy(msg) {
                    CopyPlan::TextOnly { link_preview } => {
                        let mut input = InputMessage::new().text(text).link_preview(link_preview);
                        if let Some(ents) = entities {
                            input = input.fmt_entities(ents);
                        }
                        client.send_message(target, input).await?;
                        Ok(SendOutcome::Sent)
                    }
                    CopyPlan::WithMedia(input_media) => {
                        let mut input = InputMessage::new().text(text).media(*input_media);
                        if let Some(ents) = entities {
                            input = input.fmt_entities(ents);
                        }
                        client.send_message(target, input).await?;
                        Ok(SendOutcome::Sent)
                    }
                    CopyPlan::FallbackForward => {
                        client.forward_messages(target, &[msg.id()], *from).await?;
                        Ok(SendOutcome::SentFallbackForward)
                    }
                }
            }
        },
        Payload::Album { msgs, from } => {
            let ids: Vec<i32> = msgs.iter().map(|m| m.id()).collect();
            match mode {
                SendMode::Forward => {
                    client.forward_messages(target, &ids, *from).await?;
                    Ok(SendOutcome::Sent)
                }
                SendMode::Copy => {
                    let mut medias = Vec::with_capacity(msgs.len());
                    for m in msgs {
                        let Some(media) = m.media() else {
                            break;
                        };
                        if media.to_raw_input_media().is_none() {
                            break;
                        }
                        let mut item = InputMedia::new()
                            .caption(m.text().to_string())
                            .copy_media(&media);
                        if let Some(ents) = m.fmt_entities() {
                            item = item.fmt_entities(ents.clone());
                        }
                        medias.push(item);
                    }
                    if medias.len() == msgs.len() && !medias.is_empty() {
                        client.send_album(target, medias).await?;
                        Ok(SendOutcome::Sent)
                    } else {
                        client.forward_messages(target, &ids, *from).await?;
                        Ok(SendOutcome::SentFallbackForward)
                    }
                }
            }
        }
    }
}

pub async fn resolve_reply_source(
    client: &Client,
    msg: &Message,
    groups: &[GroupEntry],
    self_ref: PeerRef,
) -> Result<Option<(Message, PeerRef)>> {
    // Mendukung reply lintas chat (misalnya "Reply in another chat" dari channel ke Saved Messages).
    if let Some(tl::enums::MessageReplyHeader::Header(header)) = msg.reply_header() {
        if let (Some(raw_peer), Some(reply_id)) = (header.reply_to_peer_id, header.reply_to_msg_id)
        {
            let peer_id = PeerId::from(raw_peer);
            let target_ref = if peer_id == self_ref.id {
                self_ref
            } else {
                let dialog_id = peer_id
                    .bot_api_dialog_id()
                    .ok_or_else(|| anyhow!("peer sumber reply tidak memiliki dialog ID"))?;
                groups
                    .iter()
                    .find(|g| g.id == dialog_id)
                    .map(|g| decode_peer_ref(&g.packed))
                    .transpose()?
                    .unwrap_or_else(|| peer_id.to_ambient_ref())
            };

            let fetched = client.get_messages_by_id(target_ref, &[reply_id]).await?;
            if let Some(Some(source_msg)) = fetched.into_iter().next() {
                return Ok(Some((source_msg, target_ref)));
            }
            return Ok(None);
        }
    }

    let Some(replied) = msg.get_reply().await? else {
        return Ok(None);
    };
    let from = match replied.peer_ref().await {
        Ok(Some(r)) => r,
        _ => self_ref,
    };
    Ok(Some((replied, from)))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn generates_clamped_album_candidate_ids() {
        let near_start = album_candidate_ids(3);
        assert_eq!(*near_start.first().unwrap(), 1);
        assert_eq!(*near_start.last().unwrap(), 12);

        let mid = album_candidate_ids(100);
        assert_eq!(mid.len(), 19);
        assert_eq!(*mid.first().unwrap(), 91);
        assert_eq!(*mid.last().unwrap(), 109);
    }

    #[test]
    fn filters_and_sorts_album_ids_by_grouped_id() {
        let candidates = vec![
            (99, Some(111)),
            (102, Some(777)),
            (100, Some(777)),
            (101, Some(777)),
            (101, Some(777)),
            (103, None),
        ];
        assert_eq!(select_album_ids(101, 777, &candidates), vec![100, 101, 102]);
        assert_eq!(select_album_ids(101, 999, &candidates), vec![101]);
    }

    #[test]
    fn shifts_utf16_entities_and_roundtrips_tl_bytes() {
        // Emoji 🔥 = 2 UTF-16 code units; "/broadcast " = 11 UTF-16 code units.
        let full = "/broadcast 🔥 Promo Hebat";
        let body = "🔥 Promo Hebat";
        let start_byte = full.len() - body.len();
        let ents = vec![
            tl::types::MessageEntityBold {
                offset: 11,
                length: 8,
            }
            .into(),
            tl::types::MessageEntityBlockquote {
                collapsed: true,
                offset: 0,
                length: 25,
            }
            .into(),
        ];

        let shifted = slice_entities(full, start_byte, body, Some(&ents));
        assert_eq!(shifted.len(), 2);
        assert!(matches!(
            shifted[0],
            tl::enums::MessageEntity::Bold(tl::types::MessageEntityBold {
                offset: 0,
                length: 8
            })
        ));
        assert!(matches!(
            shifted[1],
            tl::enums::MessageEntity::Blockquote(tl::types::MessageEntityBlockquote {
                collapsed: true,
                offset: 0,
                length: 14
            })
        ));

        let encoded = encode_entities(&shifted);
        let decoded = decode_entities(&encoded);
        assert_eq!(decoded, shifted);
    }
}
