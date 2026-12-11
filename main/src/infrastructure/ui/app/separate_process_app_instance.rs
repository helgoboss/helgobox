use crate::domain::InstanceId;
use crate::infrastructure::plugin::BackboneShell;
use crate::infrastructure::proto::Reply;
use crate::infrastructure::ui::{AppCallback, AppInstance, AppPage, InstanceRef};
use anyhow::{Context, bail};
use reaper_high::Reaper;
use reaper_medium::{Hwnd, MessageBoxResult, MessageBoxType};
use std::path::{Path, PathBuf};
use std::process::Child;
use std::thread;
use std::time::{Duration, Instant};
use swell_ui::Window;
use tempfile::TempDir;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tracing::info;
use url::Url;

#[derive(Debug)]
pub struct SeparateProcessAppInstance {
    instance_id: InstanceId,
    transport_kind: SeparateProcessTransportKind,
    running_state: Option<SeparateProcessAppRunningState>,
}

#[derive(Copy, Clone, Eq, PartialEq, Debug)]
pub enum SeparateProcessTransportKind {
    /// gRPC Remote Procedure Calls.
    Grpc,
    /// Unix Domain Socket.
    Uds,
}

#[derive(Debug)]
struct SeparateProcessAppRunningState {
    process: std::process::Child,
    is_visible: bool,
    has_focus: bool,
    transport: SeparateProcessTransport,
}

#[derive(Debug)]
pub enum SeparateProcessTransport {
    /// gRPC service is served globally across all app instances, so no need to
    /// create another transport.
    Grpc,
    Uds(UdsTransport),
}

#[derive(Debug)]
pub struct UdsTransport {
    _socket_dir: TempDir,
    socket_path: PathBuf,
    direct_msg_sender: mpsc::Sender<Reply>,
    event_subscription_join_handle: JoinHandle<anyhow::Result<()>>,
}

impl UdsTransport {
    pub fn start(instance_id: InstanceId) -> anyhow::Result<Self> {
        #[cfg(windows)]
        {
            let _ = instance_id;
            bail!("UdsTransport not supported on Windows");
        }
        #[cfg(unix)]
        {
            use crate::infrastructure::proto::{ProtoReceivers, Request, reply};
            use crate::infrastructure::ui::app::handlers::process_request;
            use tokio_util::codec::{FramedRead, FramedWrite};

            async fn run_uds_connection(
                socket: tokio::net::UnixStream,
                event_receivers: ProtoReceivers,
                mut direct_msg_receiver: mpsc::Receiver<Reply>,
                instance_id: InstanceId,
            ) -> anyhow::Result<()> {
                use bytes::Bytes;
                use futures::{SinkExt, StreamExt};
                use prost::Message;
                use tokio_util::codec::LengthDelimitedCodec;

                // Get reader and writer for reading from and writing into socket
                let (read_half, write_half) = socket.into_split();
                let codec = LengthDelimitedCodec::builder()
                    .max_frame_length(64 * 1024 * 1024)
                    .new_codec();
                let mut reader = FramedRead::new(read_half, codec.clone());
                let mut writer = FramedWrite::new(write_half, codec);

                // Keep processing incoming messages
                let receive = async {
                    while let Some(result) = reader.next().await {
                        let request = Request::decode(result?)?;
                        if let Err(error) = process_request(request) {
                            tracing::error!(msg = "error while processing request", %error);
                        }
                    }
                    Ok::<(), anyhow::Error>(())
                };

                // Keep sending outgoing messages
                let mut events = event_receivers.get_stream_for_instance(instance_id);
                let send = async {
                    loop {
                        let response = tokio::select! {
                            // Global events
                            result = events.next() => {
                                match result {
                                    Some(Ok(event_reply)) => {
                                        Reply {
                                            value: Some(reply::Value::EventReply(event_reply)),
                                        }
                                    },
                                    Some(Err(error)) => {
                                        tracing::warn!("{error}");
                                        continue;
                                    }
                                    None => break,
                                }
                            }
                            // Direct messages
                            result = direct_msg_receiver.recv() => {
                                match result {
                                    Some(reply) => reply,
                                    None => break,
                                }
                            }
                        };

                        writer.send(Bytes::from(response.encode_to_vec())).await?;
                    }

                    Ok::<(), anyhow::Error>(())
                };
                // Handle both directions concurrently
                tokio::select! {
                    result = receive => result,
                    result = send => result,
                }
            }

            let socket_dir = tempfile::tempdir_in("/tmp")?;
            let socket_path = socket_dir.path().join("ipc.sock");
            // We need to create a std listener first because we are not yet running in a tokio runtime
            let unix_listener = std::os::unix::net::UnixListener::bind(&socket_path)?;
            unix_listener.set_nonblocking(true)?;
            let (direct_msg_sender, direct_msg_receiver) = mpsc::channel::<Reply>(256);
            let proto_hub = BackboneShell::get().proto_hub().clone();
            let join_handle = BackboneShell::get().spawn_in_async_runtime(async move {
                // Now that we are in a tokio runtime, we can convert the std listener to a tokio one
                let unix_listener = tokio::net::UnixListener::from_std(unix_listener)?;
                let (unix_stream, _addr) = unix_listener
                    .accept()
                    .await
                    .context("failed to accept socket")?;
                let proto_receivers = proto_hub.senders().subscribe_to_all();
                crate::infrastructure::ui::app::separate_process_app_instance::run_uds_connection(
                    unix_stream,
                    proto_receivers,
                    direct_msg_receiver,
                    instance_id,
                )
                .await?;
                Ok::<(), anyhow::Error>(())
            });
            let transport = Self {
                _socket_dir: socket_dir,
                socket_path,
                direct_msg_sender,
                event_subscription_join_handle: join_handle,
            };
            Ok(transport)
        }
    }
}

impl Drop for SeparateProcessAppInstance {
    fn drop(&mut self) {
        let _ = self.stop();
    }
}

impl SeparateProcessAppInstance {
    pub fn new(instance_id: InstanceId, transport_kind: SeparateProcessTransportKind) -> Self {
        Self {
            instance_id,
            transport_kind,
            running_state: None,
        }
    }
}

impl AppInstance for SeparateProcessAppInstance {
    fn is_running(&self) -> bool {
        self.running_state.is_some()
    }

    fn has_focus(&self) -> bool {
        self.running_state.as_ref().is_some_and(|s| s.has_focus)
    }

    fn is_visible(&self) -> bool {
        self.running_state.as_ref().is_some_and(|s| s.is_visible)
    }

    fn start_or_show(
        &mut self,
        owning_window: Window,
        location: Option<AppPage>,
    ) -> anyhow::Result<()> {
        if self.transport_kind == SeparateProcessTransportKind::Grpc {
            let backbone_shell = BackboneShell::get();
            if !backbone_shell.server_is_running() {
                let msg = "On this system, the Helgobox App (the fancy user interface for Playtime and ReaLearn Projection) only works while the Helgobox server is active. If you press OK, the server will start automatically and remain enabled in the future.\n\nYou can disable it at any time in the Helgobox Plug-In by choosing Menu → Server → Disable and stop.";
                let result = Reaper::get().medium_reaper().show_message_box(
                    msg,
                    "Helgobox",
                    MessageBoxType::OkayCancel,
                );
                if result == MessageBoxResult::Cancel {
                    return Ok(());
                }
                backbone_shell.start_server_persistently()?;
            }
        }
        // App already running. Just need to show the window.
        if let Some(s) = &mut self.running_state {
            BackboneShell::get()
                .proto_hub()
                .request_show(self.instance_id);
            s.is_visible = true;
            return Ok(());
        }
        // App not running yet.
        let program = if cfg!(target_os = "windows") {
            "helgobox.exe"
        } else if cfg!(target_os = "macos") {
            "Contents/MacOS/helgobox"
        } else if cfg!(target_os = "linux") {
            "helgobox"
        } else {
            bail!("OS not supported");
        };
        // Build command
        let app_base_dir = BackboneShell::app_binary_base_dir_path();
        let mut command = std::process::Command::new(app_base_dir.join(program));
        let server_grpc_port = BackboneShell::get().config().server_grpc_port();
        command.arg("--mode").arg("guest");
        command.arg("--connection");
        let transport = match self.transport_kind {
            SeparateProcessTransportKind::Grpc => {
                command.arg(format!("grpc://localhost:{server_grpc_port}"));
                SeparateProcessTransport::Grpc
            }
            SeparateProcessTransportKind::Uds => {
                let uds_transport = UdsTransport::start(self.instance_id)?;
                let socket_url = build_socket_url(&uds_transport.socket_path, self.instance_id)?;
                command.arg(socket_url.as_str());
                SeparateProcessTransport::Uds(uds_transport)
            }
        };
        #[cfg(target_os = "macos")]
        {
            // macOS doesn't support ownership relationship with an out-of-process window.
            // That's also why separate-process mode is not really a good option on macOS.
            let _ = owning_window;
        }
        #[cfg(target_os = "linux")]
        {
            if let Some(xid) = owning_window.x11_window_id() {
                command
                    .env("GDK_BACKEND", "x11")
                    .arg("--host-window-handle")
                    .arg(format!("0x{xid:x}"));
            }
        }
        #[cfg(target_os = "windows")]
        {
            command
                .arg("--host-window-handle")
                .arg(format!("0x{:x}", owning_window.raw() as usize));
        }
        let initial_location = location.unwrap_or(AppPage::Projection(0.into()));
        command
            .arg("--location")
            .arg(initial_location.location(InstanceRef::Id(self.instance_id)));
        // Invoke command
        info!("Invoking {command:?}");
        let process = command.spawn()?;
        let running_state = SeparateProcessAppRunningState {
            process,
            transport,
            is_visible: true,
            has_focus: true,
        };
        self.running_state = Some(running_state);
        Ok(())
    }

    fn hide(&mut self) -> anyhow::Result<()> {
        if let Some(s) = &mut self.running_state {
            BackboneShell::get()
                .proto_hub()
                .request_hide(self.instance_id);
            s.is_visible = false;
        }
        Ok(())
    }

    fn stop(&mut self) -> anyhow::Result<()> {
        let Some(mut running_state) = self.running_state.take() else {
            return Ok(());
        };
        // Ask app to close gratefully
        BackboneShell::get()
            .proto_hub()
            .request_quit(self.instance_id);
        // Wait until process done or kill if it takes too long
        wait_or_kill(&mut running_state.process, Duration::from_millis(500))?;
        // Tear down transport if necessary
        match running_state.transport {
            SeparateProcessTransport::Grpc => {}
            SeparateProcessTransport::Uds(transport) => {
                transport.event_subscription_join_handle.abort();
            }
        }
        Ok(())
    }

    fn send(&self, reply: Reply) -> anyhow::Result<()> {
        let running_state = self.running_state.as_ref().context("app not running")?;
        match &running_state.transport {
            SeparateProcessTransport::Grpc => {
                // Not relevant here. A gRPC-based separate-process instance subscribes itself to all events
                // via normal gRPC.
                bail!("should not be used in gRPC-based separate-process app instance")
            }
            SeparateProcessTransport::Uds(transport) => {
                transport.direct_msg_sender.blocking_send(reply)?;
                Ok(())
            }
        }
    }

    fn notify_app_is_ready(&mut self, callback: AppCallback) {
        // Not relevant here
        let _ = callback;
    }

    fn window(&self) -> Option<Hwnd> {
        None
    }

    fn notify_app_has_focus(&mut self, value: bool) {
        info!(msg = "notify_app_has_focus", value, ?self.instance_id);
        if let Some(s) = &mut self.running_state {
            s.has_focus = value;
        }
    }
}

fn wait_or_kill(child: &mut Child, timeout: Duration) -> std::io::Result<()> {
    let deadline = Instant::now() + timeout;
    loop {
        if child.try_wait()?.is_some() {
            // Process exited cleanly and has been reaped.
            return Ok(());
        }
        if Instant::now() >= deadline {
            child.kill()?;
            child.wait()?;
            return Ok(());
        }
        thread::sleep(Duration::from_millis(10));
    }
}

fn build_socket_url(socket_path: &Path, instance_id: InstanceId) -> anyhow::Result<Url> {
    let file_url =
        Url::from_file_path(socket_path).map_err(|_| anyhow::anyhow!("Invalid socket path"))?;
    let mut url = Url::parse(&format!("unix://{}", file_url.path()))?;
    url.query_pairs_mut()
        .append_pair("hostInstanceId", &instance_id.to_string());
    Ok(url)
}
