use crate::models::{Settings, UiStyle};
use crate::storage::JsonStore;
use crate::ui::format::{split_telegram, strip_html_to_plain};
use grammers_client::message::InputMessage;
use grammers_client::{Client, InvocationError};
use grammers_session::types::PeerRef;
use std::time::{Duration, Instant};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

const MIN_EDIT_INTERVAL: Duration = Duration::from_secs(5);

#[derive(Debug, Clone)]
pub enum NotifyMsg {
    Post(String),
    ProgressStart(String),
    ProgressUpdate(String),
    ProgressFinish(String),
}

fn is_entity_error(err: &InvocationError) -> bool {
    matches!(
        err,
        InvocationError::Rpc(rpc)
            if rpc.name.contains("ENTITIES")
                || rpc.name.contains("ENTITY")
                || rpc.name.contains("PARSE")
    )
}

fn is_not_modified(err: &InvocationError) -> bool {
    matches!(err, InvocationError::Rpc(rpc) if rpc.name == "MESSAGE_NOT_MODIFIED")
}

fn is_flood_wait(err: &InvocationError) -> bool {
    matches!(err, InvocationError::Rpc(rpc) if rpc.name == "FLOOD_WAIT")
}

fn build_input(style: UiStyle, text: &str) -> InputMessage {
    match style {
        UiStyle::Rich => InputMessage::new().html(text),
        UiStyle::Plain => InputMessage::new().text(text),
    }
}

pub async fn send_formatted(
    client: &Client,
    peer: PeerRef,
    style: UiStyle,
    text: &str,
) -> Result<Option<i32>, InvocationError> {
    let mut last_id = None;
    for chunk in split_telegram(text) {
        let res = client.send_message(peer, build_input(style, &chunk)).await;
        let sent = match res {
            Ok(msg) => msg,
            Err(err) if style == UiStyle::Rich && is_entity_error(&err) => {
                tracing::warn!(error = %err, "format HTML ditolak Telegram, fallback ke plain");
                let plain = strip_html_to_plain(&chunk);
                client
                    .send_message(peer, InputMessage::new().text(plain))
                    .await?
            }
            Err(err) => return Err(err),
        };
        last_id = Some(sent.id());
    }
    Ok(last_id)
}

async fn edit_single(
    client: &Client,
    peer: PeerRef,
    msg_id: i32,
    style: UiStyle,
    chunk: &str,
) -> Result<(), InvocationError> {
    match client
        .edit_message(peer, msg_id, build_input(style, chunk))
        .await
    {
        Ok(()) => Ok(()),
        Err(err) if is_not_modified(&err) => Ok(()),
        Err(err) if style == UiStyle::Rich && is_entity_error(&err) => {
            tracing::warn!(error = %err, "edit HTML ditolak Telegram, fallback ke plain");
            let plain = strip_html_to_plain(chunk);
            match client
                .edit_message(peer, msg_id, InputMessage::new().text(plain))
                .await
            {
                Ok(()) => Ok(()),
                Err(e) if is_not_modified(&e) => Ok(()),
                Err(e) => Err(e),
            }
        }
        Err(err) => Err(err),
    }
}

pub fn spawn_notifier(
    client: Client,
    admin_peer: PeerRef,
    settings: JsonStore<Settings>,
) -> (mpsc::UnboundedSender<NotifyMsg>, JoinHandle<()>) {
    let (tx, mut rx) = mpsc::unbounded_channel::<NotifyMsg>();
    let handle = tokio::spawn(async move {
        let mut progress_msg_id: Option<i32> = None;
        let mut last_edit = Instant::now() - MIN_EDIT_INTERVAL;

        while let Some(item) = rx.recv().await {
            let style = settings.read(|s| s.ui_style).await;
            match item {
                NotifyMsg::Post(text) => {
                    if let Err(e) = send_formatted(&client, admin_peer, style, &text).await {
                        tracing::error!(error = %e, "gagal mengirim notifikasi ke Saved Messages");
                    }
                }
                NotifyMsg::ProgressStart(text) => {
                    match send_formatted(&client, admin_peer, style, &text).await {
                        Ok(id) => {
                            progress_msg_id = id;
                            last_edit = Instant::now();
                        }
                        Err(e) => {
                            progress_msg_id = None;
                            tracing::error!(error = %e, "gagal mengirim pesan awal progress");
                        }
                    }
                }
                NotifyMsg::ProgressUpdate(text) => {
                    if last_edit.elapsed() < MIN_EDIT_INTERVAL {
                        continue;
                    }
                    let chunks = split_telegram(&text);
                    if let (Some(msg_id), Some(single)) =
                        (progress_msg_id, (chunks.len() == 1).then(|| &chunks[0]))
                    {
                        match edit_single(&client, admin_peer, msg_id, style, single).await {
                            Ok(()) => {
                                last_edit = Instant::now();
                            }
                            Err(e) if is_flood_wait(&e) => {
                                tracing::warn!(error = %e, "edit progress kena FLOOD_WAIT, dilewati");
                                last_edit = Instant::now();
                            }
                            Err(e) => {
                                tracing::warn!(error = %e, "edit progress gagal, kirim pesan baru");
                                if let Ok(new_id) =
                                    send_formatted(&client, admin_peer, style, &text).await
                                {
                                    progress_msg_id = new_id;
                                    last_edit = Instant::now();
                                }
                            }
                        }
                    } else if let Ok(new_id) =
                        send_formatted(&client, admin_peer, style, &text).await
                    {
                        progress_msg_id = new_id;
                        last_edit = Instant::now();
                    }
                }
                NotifyMsg::ProgressFinish(text) => {
                    let chunks = split_telegram(&text);
                    let edited = if let (Some(msg_id), Some(single)) =
                        (progress_msg_id, (chunks.len() == 1).then(|| &chunks[0]))
                    {
                        edit_single(&client, admin_peer, msg_id, style, single)
                            .await
                            .is_ok()
                    } else {
                        false
                    };
                    if !edited {
                        if let Err(e) = send_formatted(&client, admin_peer, style, &text).await {
                            tracing::error!(error = %e, "gagal mengirim ringkasan akhir");
                        }
                    }
                    progress_msg_id = None;
                }
            }
        }
    });
    (tx, handle)
}
