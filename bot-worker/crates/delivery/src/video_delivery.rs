//! `src/core/video-delivery.ts`: sending a video.
//!
//! The original first lets `ffmpeg` cut a cover picture out of the video and
//! uploads it. The App connection then drops its key, because a video message of
//! the App has no cover. So the cover is left out and the video is sent at once.
use bytes::Bytes;
use tb_core_api::{Channel, MediaKind, SendInput, SendOptions};
use tb_js::Res;

pub async fn send_core_video(channel: &Channel, chat_id: &str, body: Bytes, file_name: &str, options: SendOptions) -> Res {
    let video = SendInput::Media { kind: MediaKind::Video, source: body, file_name: Some(file_name.to_owned()), caption: None };
    channel.send(chat_id, video, options).await.map(|_| ())
}
