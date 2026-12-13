use std::{
    future::Future,
    pin::Pin,
    sync::Arc,
    time::Duration,
};

use bridge::instance::InstanceContentSummary;
use serde::{Deserialize, Serialize};
use tokio::{
    io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt},
    sync::{Notify, watch},
};
use uuid::Uuid;

pub const MINECRAFT_DISCORD_APP_ID: &str = "1402418491272986635";

const OP_HANDSHAKE: u32 = 0;
const OP_FRAME: u32 = 1;
const OP_CLOSE: u32 = 2;
const OP_PING: u32 = 3;
const OP_PONG: u32 = 4;

const MAX_FRAME_LEN: usize = 1024 * 1024;
const IO_TIMEOUT: Duration = Duration::from_secs(5);
const CLEAR_TIMEOUT: Duration = Duration::from_millis(500);
const INITIAL_BACKOFF: Duration = Duration::from_secs(2);
const MAX_BACKOFF: Duration = Duration::from_secs(60);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DiscordPresenceTarget {
    pub pid: u32,
    pub start_timestamp_secs: u64,
}

#[derive(Clone)]
pub struct DiscordRpcManager {
    tx: watch::Sender<Option<DiscordPresenceTarget>>,
    shutdown_tx: watch::Sender<bool>,
    worker_done: Arc<Notify>,
}

impl DiscordRpcManager {
    pub fn new(runtime: &tokio::runtime::Handle) -> Self {
        let (tx, rx) = watch::channel(None);
        let (shutdown_tx, shutdown_rx) = watch::channel(false);
        let worker_done = Arc::new(Notify::new());

        let done_signal = Arc::clone(&worker_done);
        runtime.spawn(async move {
            run_worker(rx, shutdown_rx, connect_discord_ipc).await;
            done_signal.notify_waiters();
        });

        Self {
            tx,
            shutdown_tx,
            worker_done,
        }
    }

    pub fn set_target(&self, _target: Option<DiscordPresenceTarget>) {
        self.tx.send_if_modified(|current| {
            if current.is_none() {
                false
            } else {
                *current = None;
                true
            }
        });
    }

    pub async fn shutdown(&self) {
        let notified = self.worker_done.notified();
        let _ = self.shutdown_tx.send(true);
        let _ = tokio::time::timeout(Duration::from_secs(1), notified).await;
    }
}

trait IpcStream: AsyncRead + AsyncWrite + Unpin + Send {}
impl<T: AsyncRead + AsyncWrite + Unpin + Send> IpcStream for T {}

type BoxedStream = Box<dyn IpcStream>;
type ConnectFuture = Pin<Box<dyn Future<Output = std::io::Result<BoxedStream>> + Send>>;

struct ActiveConnection {
    stream: BoxedStream,
    active_target: DiscordPresenceTarget,
}

#[derive(Serialize)]
struct HandshakePayload<'a> {
    v: u8,
    client_id: &'a str,
}

#[derive(Serialize)]
struct SetActivityCommand<'a> {
    cmd: &'static str,
    args: SetActivityArgs,
    nonce: &'a str,
}

#[derive(Serialize)]
struct SetActivityArgs {
    pid: u32,
    #[serde(skip_serializing_if = "Option::is_none")]
    activity: Option<ActivityPayload>,
}

#[derive(Serialize)]
struct ActivityPayload {
    timestamps: ActivityTimestamps,
}

#[derive(Serialize)]
struct ActivityTimestamps {
    start: u64,
}

#[derive(Deserialize)]
struct IpcResponseEnvelope<'a> {
    #[serde(borrow)]
    evt: Option<&'a str>,
    #[serde(borrow)]
    data: Option<IpcErrorData<'a>>,
}

#[derive(Deserialize)]
struct IpcErrorData<'a> {
    code: Option<i64>,
    #[serde(borrow)]
    message: Option<&'a str>,
}

fn next_backoff(current: Duration) -> Duration {
    current.saturating_mul(2).min(MAX_BACKOFF)
}

fn build_handshake_payload() -> Vec<u8> {
    serde_json::to_vec(&HandshakePayload {
        v: 1,
        client_id: MINECRAFT_DISCORD_APP_ID,
    })
    .expect("handshake serialization should never fail")
}

fn build_set_activity_payload(pid: u32, start_timestamp_secs: Option<u64>, nonce: &str) -> Vec<u8> {
    let activity = start_timestamp_secs.map(|start| ActivityPayload {
        timestamps: ActivityTimestamps { start },
    });
    serde_json::to_vec(&SetActivityCommand {
        cmd: "SET_ACTIVITY",
        args: SetActivityArgs { pid, activity },
        nonce,
    })
    .expect("SET_ACTIVITY serialization should never fail")
}

fn encode_frame(opcode: u32, payload: &[u8]) -> std::io::Result<Vec<u8>> {
    let len = u32::try_from(payload.len()).map_err(|_| {
        std::io::Error::new(std::io::ErrorKind::InvalidInput, "Discord IPC payload too large")
    })?;
    let mut buf = Vec::with_capacity(8 + payload.len());
    buf.extend_from_slice(&opcode.to_le_bytes());
    buf.extend_from_slice(&len.to_le_bytes());
    buf.extend_from_slice(payload);
    Ok(buf)
}

async fn write_frame<W: AsyncWrite + Unpin>(
    writer: &mut W,
    opcode: u32,
    payload: &[u8],
    timeout: Duration,
) -> std::io::Result<()> {
    let frame = encode_frame(opcode, payload)?;
    tokio::time::timeout(timeout, async {
        writer.write_all(&frame).await?;
        writer.flush().await
    })
    .await
    .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Discord IPC write timed out"))?
}

async fn read_frame<R: AsyncRead + Unpin>(reader: &mut R) -> std::io::Result<(u32, Vec<u8>)> {
    let mut header = [0u8; 8];
    reader.read_exact(&mut header).await?;
    let opcode = u32::from_le_bytes(header[0..4].try_into().unwrap());
    let len = u32::from_le_bytes(header[4..8].try_into().unwrap()) as usize;
    if len > MAX_FRAME_LEN {
        return Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Discord IPC frame too large: {len} bytes"),
        ));
    }
    let mut payload = vec![0u8; len];
    if len > 0 {
        reader.read_exact(&mut payload).await?;
    }
    Ok((opcode, payload))
}

fn parse_error_message(payload: &[u8]) -> Option<String> {
    let envelope: IpcResponseEnvelope<'_> = serde_json::from_slice(payload).ok()?;
    if envelope.evt == Some("ERROR") {
        let code = envelope.data.as_ref().and_then(|d| d.code);
        let msg = envelope.data.as_ref().and_then(|d| d.message).unwrap_or("unknown error");
        return Some(match code {
            Some(code) => format!("Discord IPC error {code}: {msg}"),
            None => format!("Discord IPC error: {msg}"),
        });
    }
    None
}

async fn handshake(stream: &mut BoxedStream) -> std::io::Result<()> {
    let handshake_payload = build_handshake_payload();
    write_frame(stream, OP_HANDSHAKE, &handshake_payload, IO_TIMEOUT).await?;

    let (opcode, response) = tokio::time::timeout(IO_TIMEOUT, read_frame(stream))
        .await
        .map_err(|_| std::io::Error::new(std::io::ErrorKind::TimedOut, "Discord IPC handshake timed out"))??;

    match opcode {
        OP_FRAME => {
            if let Some(err) = parse_error_message(&response) {
                return Err(std::io::Error::new(std::io::ErrorKind::PermissionDenied, err));
            }
            Ok(())
        },
        OP_CLOSE => Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "Discord IPC closed connection during handshake",
        )),
        other => Err(std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("Unexpected Discord IPC handshake opcode: {other}"),
        )),
    }
}

async fn clear_and_close(mut conn: ActiveConnection) {
    let nonce = Uuid::new_v4().to_string();
    let payload = build_set_activity_payload(conn.active_target.pid, None, &nonce);
    let _ = write_frame(&mut conn.stream, OP_FRAME, &payload, CLEAR_TIMEOUT).await;
    let _ = write_frame(&mut conn.stream, OP_CLOSE, b"{}", CLEAR_TIMEOUT).await;
    let _ = tokio::time::timeout(CLEAR_TIMEOUT, conn.stream.shutdown()).await;
}

async fn run_worker<F>(
    mut rx: watch::Receiver<Option<DiscordPresenceTarget>>,
    mut shutdown_rx: watch::Receiver<bool>,
    connect: F,
) where
    F: Fn() -> ConnectFuture + Send,
{
    let mut conn: Option<ActiveConnection> = None;
    let mut backoff = INITIAL_BACKOFF;
    let mut logged_connect_failure = false;
    let mut logged_error_response = false;

    loop {
        let shutting_down = *shutdown_rx.borrow_and_update();
        if shutting_down {
            if let Some(active) = conn.take() {
                clear_and_close(active).await;
            }
            break;
        }

        let target = *rx.borrow_and_update();
        let Some(target) = target else {
            if let Some(active) = conn.take() {
                clear_and_close(active).await;
            }
            backoff = INITIAL_BACKOFF;
            logged_connect_failure = false;
            logged_error_response = false;

            tokio::select! {
                res = rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
            continue;
        };

        if conn.is_none() {
            let connect_res = connect().await;
            match connect_res {
                Ok(mut stream) => match handshake(&mut stream).await {
                    Ok(()) => {
                        let nonce = Uuid::new_v4().to_string();
                        let payload = build_set_activity_payload(
                            target.pid,
                            Some(target.start_timestamp_secs),
                            &nonce,
                        );
                        if let Err(err) = write_frame(&mut stream, OP_FRAME, &payload, IO_TIMEOUT).await {
                            if !logged_connect_failure {
                                log::debug!("Failed to send Discord Rich Presence activity: {err}");
                                logged_connect_failure = true;
                            }
                        } else {
                            log::debug!(
                                "Connected to Discord IPC for Minecraft PID {} (start={})",
                                target.pid,
                                target.start_timestamp_secs
                            );
                            backoff = INITIAL_BACKOFF;
                            logged_connect_failure = false;
                            logged_error_response = false;
                            conn = Some(ActiveConnection {
                                stream,
                                active_target: target,
                            });
                            continue;
                        }
                    },
                    Err(err) => {
                        if !logged_connect_failure {
                            log::debug!("Discord IPC handshake failed: {err}");
                            logged_connect_failure = true;
                        }
                    },
                },
                Err(err) => {
                    if !logged_connect_failure {
                        log::debug!("Discord IPC not available ({err}); retrying with backoff");
                        logged_connect_failure = true;
                    }
                },
            }

            let delay = backoff;
            backoff = next_backoff(backoff);

            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                res = rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
            continue;
        }

        if let Some(active) = conn.as_mut() && active.active_target != target {
            if active.active_target.pid != target.pid {
                let clear_nonce = Uuid::new_v4().to_string();
                let clear_payload = build_set_activity_payload(active.active_target.pid, None, &clear_nonce);
                if let Err(err) = write_frame(&mut active.stream, OP_FRAME, &clear_payload, IO_TIMEOUT).await {
                    log::debug!("Discord IPC disconnected while switching PID: {err}");
                    conn = None;
                    continue;
                }
            }

            let nonce = Uuid::new_v4().to_string();
            let payload = build_set_activity_payload(
                target.pid,
                Some(target.start_timestamp_secs),
                &nonce,
            );
            if let Err(err) = write_frame(&mut active.stream, OP_FRAME, &payload, IO_TIMEOUT).await {
                log::debug!("Discord IPC disconnected while updating activity: {err}");
                conn = None;
                continue;
            }

            active.active_target = target;
        }

        let Some(active) = conn.as_mut() else {
            continue;
        };

        let mut disconnected = false;
        tokio::select! {
            res = rx.changed() => {
                if res.is_err() {
                    if let Some(active) = conn.take() {
                        clear_and_close(active).await;
                    }
                    break;
                }
            }
            res = shutdown_rx.changed() => {
                if res.is_err() || *shutdown_rx.borrow() {
                    if let Some(active) = conn.take() {
                        clear_and_close(active).await;
                    }
                    break;
                }
            }
            frame = read_frame(&mut active.stream) => {
                match frame {
                    Ok((OP_PING, payload)) => {
                        if let Err(err) = write_frame(&mut active.stream, OP_PONG, &payload, IO_TIMEOUT).await {
                            log::debug!("Discord IPC failed to reply PONG: {err}");
                            disconnected = true;
                        }
                    },
                    Ok((OP_CLOSE, _)) => {
                        log::debug!("Discord IPC closed by Discord client");
                        disconnected = true;
                    },
                    Ok((OP_FRAME, payload)) => {
                        if !logged_error_response && let Some(err) = parse_error_message(&payload) {
                            log::warn!("{err}");
                            logged_error_response = true;
                        }
                    },
                    Ok(_) => {},
                    Err(err) => {
                        log::debug!("Discord IPC disconnected: {err}");
                        disconnected = true;
                    },
                }
            }
        }

        if disconnected {
            conn = None;
            logged_connect_failure = true;
            let delay = backoff;
            backoff = next_backoff(backoff);

            tokio::select! {
                _ = tokio::time::sleep(delay) => {}
                res = rx.changed() => {
                    if res.is_err() {
                        break;
                    }
                }
                res = shutdown_rx.changed() => {
                    if res.is_err() || *shutdown_rx.borrow() {
                        break;
                    }
                }
            }
        }
    }
}

fn connect_discord_ipc() -> ConnectFuture {
    Box::pin(async move {
        #[cfg(windows)]
        {
            connect_windows_pipe().await
        }
        #[cfg(unix)]
        {
            connect_unix_socket().await
        }
        #[cfg(not(any(windows, unix)))]
        {
            Err(std::io::Error::new(
                std::io::ErrorKind::Unsupported,
                "Discord IPC is unsupported on this platform",
            ))
        }
    })
}

#[cfg(windows)]
async fn connect_windows_pipe() -> std::io::Result<BoxedStream> {
    use tokio::net::windows::named_pipe::ClientOptions;
    const ERROR_PIPE_BUSY: i32 = 231;

    let mut last_err = None;
    for i in 0..10 {
        let pipe_path = format!(r"\\.\pipe\discord-ipc-{i}");
        for attempt in 0..3 {
            match ClientOptions::new().open(&pipe_path) {
                Ok(client) => return Ok(Box::new(client)),
                Err(err) if err.raw_os_error() == Some(ERROR_PIPE_BUSY) && attempt < 2 => {
                    last_err = Some(err);
                    tokio::time::sleep(Duration::from_millis(50)).await;
                },
                Err(err) => {
                    last_err = Some(err);
                    break;
                },
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "Discord IPC pipe not found")
    }))
}

#[cfg(unix)]
async fn connect_unix_socket() -> std::io::Result<BoxedStream> {
    use std::path::PathBuf;
    use tokio::net::UnixStream;

    let mut candidate_dirs: Vec<PathBuf> = Vec::new();
    let mut push_unique = |path: PathBuf| {
        if !candidate_dirs.contains(&path) {
            candidate_dirs.push(path);
        }
    };

    if let Some(xdg) = std::env::var_os("XDG_RUNTIME_DIR") {
        let base = PathBuf::from(xdg);
        push_unique(base.clone());
        push_unique(base.join("app/com.discordapp.Discord"));
        push_unique(base.join("app/com.discordapp.DiscordCanary"));
        push_unique(base.join("app/com.discordapp.DiscordPTB"));
        push_unique(base.join("snap.discord"));
        push_unique(base.join(".flatpak/com.discordapp.Discord/xdg-run"));
    }

    for var in ["TMPDIR", "TMP", "TEMP"] {
        if let Some(dir) = std::env::var_os(var) {
            push_unique(PathBuf::from(dir));
        }
    }
    push_unique(PathBuf::from("/tmp"));

    let mut last_err = None;
    for dir in candidate_dirs {
        for i in 0..10 {
            let socket_path = dir.join(format!("discord-ipc-{i}"));
            match tokio::time::timeout(IO_TIMEOUT, UnixStream::connect(&socket_path)).await {
                Ok(Ok(stream)) => return Ok(Box::new(stream)),
                Ok(Err(err)) => last_err = Some(err),
                Err(_) => {
                    last_err = Some(std::io::Error::new(
                        std::io::ErrorKind::TimedOut,
                        "Discord IPC socket connect timed out",
                    ));
                },
            }
        }
    }

    Err(last_err.unwrap_or_else(|| {
        std::io::Error::new(std::io::ErrorKind::NotFound, "Discord IPC socket not found")
    }))
}

fn normalize_identifier(value: &str) -> String {
    value
        .chars()
        .filter(|c| c.is_ascii_alphanumeric())
        .map(|c| c.to_ascii_lowercase())
        .collect()
}

fn is_discord_rpc_mod(id: Option<&str>, name: Option<&str>, filename: Option<&str>) -> bool {
    const KNOWN_NORMALIZED_IDS: &[&str] = &[
        "craftpresence",
        "simplediscordrpc",
        "sdrp",
        "discordrpc",
        "discordrichpresence",
        "discordpresence",
        "discordipc",
        "mc2discord",
        "kubejsdiscordrpc",
        "customdiscordrpc",
        "yetanotherdiscordrpc",
        "yadiscordrpc",
        "minediscordrpc",
        "fabricdiscordrpc",
        "forgediscordrpc",
        "neoforgediscordrpc",
        "essential",
    ];

    if let Some(id) = id {
        let normalized = normalize_identifier(id);
        if KNOWN_NORMALIZED_IDS.contains(&normalized.as_str()) {
            return true;
        }
        if normalized.contains("discord") && (normalized.contains("rpc") || normalized.contains("presence")) {
            return true;
        }
    }

    for candidate in [name, filename].into_iter().flatten() {
        let normalized = normalize_identifier(candidate);
        if normalized.contains("craftpresence") || normalized.contains("simplediscordrpc") {
            return true;
        }
        if normalized.contains("discord") && (normalized.contains("rpc") || normalized.contains("presence")) {
            return true;
        }
    }

    if let Some(filename) = filename {
        let lower_name = std::path::Path::new(filename)
            .file_name()
            .and_then(|s| s.to_str())
            .unwrap_or(filename)
            .to_ascii_lowercase();
        if lower_name.starts_with("sdrp-") || lower_name.starts_with("sdrp_") {
            return true;
        }
    }

    false
}

pub fn has_discord_rpc_mod(mods: &[InstanceContentSummary]) -> bool {
    for summary in mods {
        if !summary.enabled {
            continue;
        }

        if is_discord_rpc_mod(
            summary.content_summary.id.as_deref(),
            summary.content_summary.name.as_deref(),
            Some(summary.filename.as_ref()),
        ) {
            return true;
        }

        if let Some(modpack_files) = summary.content_summary.extra.modpack_files() {
            for modpack_file in modpack_files.iter() {
                let id = modpack_file.summary.as_ref().and_then(|s| s.id.as_deref());
                let name = modpack_file.summary.as_ref().and_then(|s| s.name.as_deref());
                let path = modpack_file.path.as_str();

                if !summary.disabled_children.is_enabled(modpack_file.default_disabled, id, name, path) {
                    continue;
                }

                if is_discord_rpc_mod(id, name, Some(path)) {
                    return true;
                }
            }
        }
    }

    false
}

#[cfg(test)]
mod tests {
    use super::*;
    use bridge::{
        instance::{ContentFolder, ContentSummary, ContentType, ContentUpdateContext, ContentUpdateStatus, InstanceContentID, ModpackFile, ModpackFilePath, ModpackFileSource},
        safe_path::SafePath,
    };
    use schema::{auxiliary::AuxDisabledChildren, content::ContentSource, loader::Loader};
    use serde_json::Value;

    fn make_mod_summary(id: Option<&str>, name: Option<&str>, filename: &str, enabled: bool) -> InstanceContentSummary {
        InstanceContentSummary {
            content_summary: Arc::new(ContentSummary {
                id: id.map(Arc::from),
                hash: [0; 20],
                filesize: None,
                name: name.map(Arc::from),
                version_str: "1.0.0".into(),
                rich_description: None,
                authors: "".into(),
                png_icon: None,
                extra: ContentType::Fabric,
            }),
            id: InstanceContentID::dangling(),
            filename: filename.into(),
            lowercase_search_keys: Arc::new([]),
            filename_hash: 0,
            modified_unix_ms: 0,
            content_folder: ContentFolder::Mods,
            relative_path: SafePath::new(filename).unwrap(),
            can_toggle: true,
            enabled,
            content_source: ContentSource::Manual,
            update: ContentUpdateContext::new(ContentUpdateStatus::Unknown, Loader::Fabric, "1.21.1"),
            disabled_children: Arc::new(AuxDisabledChildren::default()),
        }
    }

    #[test]
    fn manager_does_not_publish_rpc_targets() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        let manager = DiscordRpcManager::new(rt.handle());

        manager.set_target(Some(DiscordPresenceTarget {
            pid: 4242,
            start_timestamp_secs: 1_700_000_000,
        }));

        assert_eq!(*manager.tx.borrow(), None);
        rt.block_on(manager.shutdown());
    }

    #[test]
    fn frame_encode_and_read_roundtrip() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();
        rt.block_on(async {
            let (mut client, mut server) = tokio::io::duplex(4096);
            let payload = br#"{"v":1,"client_id":"1402418491272986635"}"#;
            write_frame(&mut client, OP_HANDSHAKE, payload, IO_TIMEOUT).await.unwrap();
            let (op, read_payload) = read_frame(&mut server).await.unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            assert_eq!(read_payload, payload);
        });
    }

    #[test]
    fn handshake_and_activity_payloads_match_official_spec() {
        let handshake: Value = serde_json::from_slice(&build_handshake_payload()).unwrap();
        assert_eq!(handshake["v"], 1);
        assert_eq!(handshake["client_id"], "1402418491272986635");

        let set_payload: Value =
            serde_json::from_slice(&build_set_activity_payload(4242, Some(1700000123), "nonce-1")).unwrap();
        assert_eq!(set_payload["cmd"], "SET_ACTIVITY");
        assert_eq!(set_payload["nonce"], "nonce-1");
        assert_eq!(set_payload["args"]["pid"], 4242);

        let activity = set_payload["args"]["activity"].as_object().unwrap();
        assert_eq!(activity.len(), 1);
        let timestamps = activity["timestamps"].as_object().unwrap();
        assert_eq!(timestamps.len(), 1);
        assert_eq!(timestamps["start"], 1700000123);
        assert!(!activity.contains_key("details"));
        assert!(!activity.contains_key("state"));
        assert!(!activity.contains_key("assets"));
        assert!(!activity.contains_key("party"));
        assert!(!activity.contains_key("buttons"));
        assert!(!activity.contains_key("secrets"));

        let clear_payload: Value =
            serde_json::from_slice(&build_set_activity_payload(4242, None, "nonce-2")).unwrap();
        assert_eq!(clear_payload["cmd"], "SET_ACTIVITY");
        assert_eq!(clear_payload["args"]["pid"], 4242);
        assert!(clear_payload["args"].as_object().unwrap().get("activity").is_none());
    }

    #[test]
    fn detects_rpc_mods_and_ignores_unrelated_mods() {
        assert!(!has_discord_rpc_mod(&[
            make_mod_summary(Some("sodium"), Some("Sodium"), "sodium-fabric-0.6.jar", true),
            make_mod_summary(Some("discord-chat"), Some("Discord Chat Bridge"), "discord-chat-1.0.jar", true),
        ]));

        assert!(has_discord_rpc_mod(&[
            make_mod_summary(Some("craftpresence"), Some("CraftPresence"), "CraftPresence-2.5.0.jar", true),
        ]));
        assert!(!has_discord_rpc_mod(&[
            make_mod_summary(Some("craftpresence"), Some("CraftPresence"), "CraftPresence-2.5.0.jar.disabled", false),
        ]));
        assert!(has_discord_rpc_mod(&[
            make_mod_summary(Some("simple-discord-rpc"), Some("Simple Discord RPC"), "SimpleDiscordRPC.jar", true),
        ]));
        assert!(has_discord_rpc_mod(&[
            make_mod_summary(None, None, "sdrp-1.20.1.jar", true),
        ]));

        let modpack = InstanceContentSummary {
            content_summary: Arc::new(ContentSummary {
                id: None,
                hash: [1; 20],
                filesize: None,
                name: Some("Test Pack".into()),
                version_str: "1.0.0".into(),
                rich_description: None,
                authors: "".into(),
                png_icon: None,
                extra: ContentType::ModrinthModpack {
                    dependencies: Default::default(),
                    files: Arc::new([ModpackFile {
                        path: ModpackFilePath::Path(SafePath::new("mods/Simple-Discord-RPC.jar").unwrap()),
                        source: ModpackFileSource::Builtin { bytes: Arc::new([]) },
                        hash: [2; 20],
                        default_disabled: false,
                        disabled_third_party_downloads: false,
                        summary: Some(Arc::new(ContentSummary {
                            id: Some("simple-discord-rpc".into()),
                            hash: [2; 20],
                            filesize: None,
                            name: Some("Simple Discord RPC".into()),
                            version_str: "3.0.0".into(),
                            rich_description: None,
                            authors: "".into(),
                            png_icon: None,
                            extra: ContentType::Fabric,
                        })),
                    }]),
                },
            }),
            id: InstanceContentID::dangling(),
            filename: "pack.mrpack".into(),
            lowercase_search_keys: Arc::new([]),
            filename_hash: 0,
            modified_unix_ms: 0,
            content_folder: ContentFolder::Mods,
            relative_path: SafePath::new("pack.mrpack").unwrap(),
            can_toggle: true,
            enabled: true,
            content_source: ContentSource::Manual,
            update: ContentUpdateContext::new(ContentUpdateStatus::Unknown, Loader::Fabric, "1.21.1"),
            disabled_children: Arc::new(AuxDisabledChildren::default()),
        };
        assert!(has_discord_rpc_mod(&[modpack]));
    }

    #[test]
    fn worker_sets_reconnects_preserving_start_time_and_clears() {
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()
            .unwrap();

        rt.block_on(async {
            let (tx, rx) = watch::channel(None);
            let (shutdown_tx, shutdown_rx) = watch::channel(false);
            let (server_tx, mut server_rx) = tokio::sync::mpsc::unbounded_channel();

            let worker = tokio::spawn(run_worker(rx, shutdown_rx, move || {
                let server_tx = server_tx.clone();
                Box::pin(async move {
                    let (client, server) = tokio::io::duplex(4096);
                    let _ = server_tx.send(server);
                    Ok(Box::new(client) as BoxedStream)
                })
            }));

            let target = DiscordPresenceTarget {
                pid: 9876,
                start_timestamp_secs: 1700001234,
            };
            let _ = tx.send(Some(target));

            // First connection: handshake + SET_ACTIVITY
            let mut srv1 = tokio::time::timeout(Duration::from_secs(2), server_rx.recv())
                .await
                .unwrap()
                .unwrap();

            let (op, hs) = read_frame(&mut srv1).await.unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            let hs_json: Value = serde_json::from_slice(&hs).unwrap();
            assert_eq!(hs_json["client_id"], MINECRAFT_DISCORD_APP_ID);

            write_frame(&mut srv1, OP_FRAME, br#"{"cmd":"DISPATCH","evt":"READY"}"#, IO_TIMEOUT)
                .await
                .unwrap();

            let (op, set1) = read_frame(&mut srv1).await.unwrap();
            assert_eq!(op, OP_FRAME);
            let set1_json: Value = serde_json::from_slice(&set1).unwrap();
            assert_eq!(set1_json["args"]["pid"], 9876);
            assert_eq!(set1_json["args"]["activity"]["timestamps"]["start"], 1700001234);

            // Simulate Discord closing / restarting
            drop(srv1);

            // Reconnection happens after backoff and preserves the original start time
            let mut srv2 = tokio::time::timeout(Duration::from_secs(5), server_rx.recv())
                .await
                .unwrap()
                .unwrap();
            let (op, _) = read_frame(&mut srv2).await.unwrap();
            assert_eq!(op, OP_HANDSHAKE);
            write_frame(&mut srv2, OP_FRAME, br#"{"cmd":"DISPATCH","evt":"READY"}"#, IO_TIMEOUT)
                .await
                .unwrap();

            let (op, set2) = read_frame(&mut srv2).await.unwrap();
            assert_eq!(op, OP_FRAME);
            let set2_json: Value = serde_json::from_slice(&set2).unwrap();
            assert_eq!(set2_json["args"]["pid"], 9876);
            assert_eq!(set2_json["args"]["activity"]["timestamps"]["start"], 1700001234);

            // Game exits -> clear activity + close
            let _ = tx.send(None);
            let (op, clear) = tokio::time::timeout(Duration::from_secs(2), read_frame(&mut srv2))
                .await
                .unwrap()
                .unwrap();
            assert_eq!(op, OP_FRAME);
            let clear_json: Value = serde_json::from_slice(&clear).unwrap();
            assert_eq!(clear_json["cmd"], "SET_ACTIVITY");
            assert_eq!(clear_json["args"]["pid"], 9876);
            assert!(clear_json["args"].as_object().unwrap().get("activity").is_none());

            let (op, _) = read_frame(&mut srv2).await.unwrap();
            assert_eq!(op, OP_CLOSE);

            let _ = shutdown_tx.send(true);
            let _ = tokio::time::timeout(Duration::from_secs(2), worker).await.unwrap();
        });
    }
}
