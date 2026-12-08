use crate::infrastructure::plugin::reaper_main_window;
use anyhow::{Context, Result, anyhow, bail};
use base::Global;
use libloading::{Library, Symbol};
use std::cell::Cell;

use crate::domain::InstanceId;
use crate::infrastructure::proto;
use crate::infrastructure::ui::app::handlers::process_request;
use prost::Message;
use reaper_high::Reaper;
use reaper_low::raw::HWND;
use reaper_medium::Hwnd;
use semver::Version;
use std::env;
use std::ffi::{CStr, CString, c_char, c_uint, c_void};
use std::path::{Path, PathBuf};
use std::ptr::{NonNull, null_mut};
use swell_ui::Window;

#[derive(Debug)]
pub struct AppLibrary {
    app_base_dir: PathBuf,
    main_library: Library,
    _dependencies: Vec<Library>,
}

impl AppLibrary {
    pub fn load(app_base_dir: PathBuf) -> Result<Self> {
        let (main_library, dependencies) = if cfg!(target_os = "windows") {
            (
                "helgobox.dll",
                [
                    // Important: This must be the first. Because below plug-in libraries
                    // depend on it.
                    "flutter_windows.dll",
                    // The rest can have an arbitrary order.
                    "bonsoir_windows_plugin.dll",
                    // "cnativeapi.dll",
                    // "dartjni.dll",
                    "helgoboss_pointer_lock_plugin.dll",
                    "irondash_engine_context_plugin.dll",
                    "screen_retriever_windows_plugin.dll",
                    "super_native_extensions.dll",
                    "super_native_extensions_plugin.dll",
                    "url_launcher_windows_plugin.dll",
                    "window_manager_plugin.dll",
                ]
                .as_slice(),
            )
        } else if cfg!(target_os = "macos") {
            (
                "Contents/MacOS/helgobox",
                [
                    // # Important: This must be the first. Because below plug-in libraries
                    // # depend on it.
                    "Contents/Frameworks/FlutterMacOS.framework/FlutterMacOS",
                    // # The rest can have an arbitrary order.
                    "Contents/Frameworks/irondash_engine_context.framework/irondash_engine_context",
                    "Contents/Frameworks/super_native_extensions.framework/super_native_extensions",
                    // # These don't need to be preloaded because they will be loaded on demand
                    // # by the Dart FFI Native Assets mechanism.
                    // "Contents/Frameworks/objective_c.framework/objective_c",
                    // # This is only necessary when loading an app compiled in debug mode.
                    // "Contents/MacOS/helgobox.debug.dylib",
                ]
                .as_slice(),
            )
        } else if cfg!(target_os = "linux") {
            (
                "helgobox.so",
                ["flutter_linux.so", "url_launcher_linux_plugin.so"].as_slice(),
            )
        } else {
            bail!("OS not supported");
        };
        let loaded_dependencies: Result<Vec<Library>> = dependencies
            .iter()
            .map(|dep| {
                let path = &app_base_dir.join(dep);
                load_library(path)
            })
            .collect();
        let loaded_dependencies = loaded_dependencies?;
        let library = AppLibrary {
            main_library: load_library(&app_base_dir.join(main_library))?,
            app_base_dir,
            _dependencies: loaded_dependencies,
        };
        library.verify_version_compatibility()?;
        Ok(library)
    }

    fn verify_version_compatibility(&self) -> Result<()> {
        let version = self.get_app_api_version()?;
        if version < MIN_APP_API_VERSION || version.major > MIN_APP_API_VERSION.major {
            bail!(
                "App API version doesn't match. Expected version: {MIN_APP_API_VERSION}. Actual version: {version}."
            );
        }
        Ok(())
    }

    fn get_app_api_version(&self) -> Result<Version> {
        let mut buf = [0; 32];
        let version_str = unsafe {
            let get_app_version: Symbol<GetAppApiVersion> = self
                .main_library
                .get(b"get_app_api_version\0")
                .map_err(|_| anyhow!("Failed to load get_api_version function"))?;
            get_app_version(buf.as_mut_ptr() as *mut c_char, buf.len());
            CStr::from_bytes_until_nul(&buf)?.to_str()?
        };
        let version = Version::parse(version_str)?;
        Ok(version)
    }

    pub fn start_app_instance(
        &self,
        parent_window: Option<Window>,
        instance_id: InstanceId,
        location: String,
    ) -> Result<AppHandle> {
        let app_base_dir_str = self
            .app_base_dir
            .to_str()
            .ok_or(anyhow!("app base dir is not an UTF-8 string"))?;
        let app_base_dir_c_string = CString::new(app_base_dir_str)
            .map_err(|_| anyhow!("app base dir contains a nul byte"))?;
        let location_c_string =
            CString::new(location).map_err(|_| anyhow!("location contains a nul byte"))?;
        with_temporarily_changed_working_directory(&self.app_base_dir, || {
            prepare_app_start();
            let main_window = Window::new(Reaper::get().main_window().as_ptr())
                .context("could not get REAPER main window")?;
            let app_handle = unsafe {
                let start_app_instance: Symbol<StartAppInstance> = self
                    .main_library
                    .get(b"start_app_instance\0")
                    .map_err(|_| anyhow!("failed to load start_app_instance function"))?;
                start_app_instance(
                    parent_window.map(|w| w.raw()).unwrap_or(null_mut()),
                    app_base_dir_c_string.as_ptr(),
                    invoke_host,
                    instance_id.into(),
                    location_c_string.as_ptr(),
                    main_window.os_window()?,
                )
            };
            let Some(app_handle) = app_handle else {
                bail!("couldn't start app");
            };
            Ok(app_handle)
        })
    }

    pub fn show_app_instance(
        &self,
        parent_window: Option<Window>,
        app_handle: AppHandle,
    ) -> Result<()> {
        unsafe {
            let show_app_instance: Symbol<ShowAppInstance> = self
                .main_library
                .get(b"show_app_instance\0")
                .map_err(|_| anyhow!("failed to load show_app_instance function"))?;
            show_app_instance(
                parent_window.map(|w| w.raw()).unwrap_or(null_mut()),
                app_handle,
            );
        };
        Ok(())
    }

    pub fn hide_app_instance(&self, app_handle: AppHandle) -> Result<()> {
        unsafe {
            let hide_app_instance: Symbol<HideAppInstance> = self
                .main_library
                .get(b"hide_app_instance\0")
                .map_err(|_| anyhow!("failed to load hide_app_instance function"))?;
            hide_app_instance(app_handle, reaper_main_window().raw());
        };
        Ok(())
    }

    pub fn app_instance_is_visible(&self, app_handle: AppHandle) -> Result<bool> {
        let visible = unsafe {
            let app_instance_is_visible: Symbol<AppInstanceIsVisible> = self
                .main_library
                .get(b"app_instance_is_visible\0")
                .map_err(|_| anyhow!("failed to load app_instance_is_visible function"))?;
            app_instance_is_visible(app_handle)
        };
        Ok(visible)
    }

    pub fn app_instance_get_window(&self, app_handle: AppHandle) -> Result<Option<Hwnd>> {
        let hwnd = unsafe {
            let get_app_instance_window: Symbol<GetAppInstanceWindow> = self
                .main_library
                .get(b"get_app_instance_window\0")
                .map_err(|_| anyhow!("failed to load get_app_instance_window function"))?;
            get_app_instance_window(app_handle)
        };
        Ok(Hwnd::new(hwnd))
    }

    pub fn app_instance_has_focus(&self, app_handle: AppHandle) -> Result<bool> {
        let visible = unsafe {
            let app_instance_has_focus: Symbol<AppInstanceHasFocus> = self
                .main_library
                .get(b"app_instance_has_focus\0")
                .map_err(|_| anyhow!("failed to load app_instance_has_focus function"))?;
            app_instance_has_focus(app_handle)
        };
        Ok(visible)
    }

    #[allow(dead_code)]
    pub fn stop_app_instance(
        &self,
        parent_window: Option<Window>,
        app_handle: AppHandle,
    ) -> Result<()> {
        unsafe {
            let stop_app_instance: Symbol<StopAppInstance> = self
                .main_library
                .get(b"stop_app_instance\0")
                .map_err(|_| anyhow!("failed to load stop_app_instance function"))?;
            stop_app_instance(
                parent_window.map(|w| w.raw()).unwrap_or(null_mut()),
                app_handle,
            );
        };
        Ok(())
    }
}

/// Function that's used from Dart in order to call the host.
///
/// Attention: This is *not* called from the main thread but from some special Flutter UI thread.
#[unsafe(no_mangle)]
extern "C" fn invoke_host(data: *const u8, length: i32) {
    // Decode payload
    let bytes = unsafe { std::slice::from_raw_parts(data, length as usize) };
    let request = proto::Request::decode(bytes).unwrap();
    // Process request
    if let Err(error) = process_request(request) {
        tracing::error!(msg = "error in synchronous phase of request processing", %error);
    }
}

pub type AppHandle = NonNull<c_void>;

/// Signature of the function that we use to query the version of the app API.
///
/// This is not the official version off the app, just the semantic version that affects how
/// the host can talk to the app. The general idea is:
///
/// 1. Host (ReaLearn) queries this app API version number (before doing anything else).
/// 2. Host checks if that version number matches his expectations (semantic versioning semantics).
/// 3. Host refuses to load the app if the expectations are not matched.
type GetAppApiVersion = unsafe extern "C" fn(version: *mut c_char, buf_size: usize);

/// Signature of the function that we use to start an app instance and show it for the first time.
///
/// # Arguments
///
/// * `parent_window` - Optional parent window handle. If you pass this, the app (if supported for
///   the OS) will render itself *within* that parent window. On macOS, this is should be an NSView.
/// * `app_base_dir_utf8_c_str`- Directory where the app is located
/// * `host_callback` - Pointer to host callback function
/// * `instance_id` - Instance ID of the ReaLearn instance associated with this new app instance.
/// * `location` - Initial location (route) within the app.
/// * `main_window` - Handle to REAPER's main window
type StartAppInstance = unsafe extern "C" fn(
    parent_window: HWND,
    app_base_dir_utf8_c_str: *const c_char,
    host_callback: HostCallback,
    instance_id: c_uint,
    location: *const c_char,
    main_window: *const c_void,
) -> Option<AppHandle>;

/// Signature of the function that we use to show an app instance.
type ShowAppInstance = unsafe extern "C" fn(parent_window: HWND, app_handle: AppHandle);

/// Signature of the function that we use to hide an app instance.
type HideAppInstance = unsafe extern "C" fn(app_handle: AppHandle, host_window: HWND);

/// Signature of the function that we use to check whether an app instance has focus.
type AppInstanceHasFocus = unsafe extern "C" fn(app_handle: AppHandle) -> bool;

/// Signature of the function that we use to check whether an app instance is visible.
type AppInstanceIsVisible = unsafe extern "C" fn(app_handle: AppHandle) -> bool;

/// Signature of the function that we use to acquire the app window.
type GetAppInstanceWindow = unsafe extern "C" fn(app_handle: AppHandle) -> HWND;

/// Signature of the function that we use to stop an app instance.
#[allow(dead_code)]
type StopAppInstance = unsafe extern "C" fn(parent_window: HWND, app_handle: AppHandle);

/// Signature of the function that's used from the app in order to call the host.
type HostCallback = extern "C" fn(data: *const u8, length: i32);

fn load_library(path: &Path) -> Result<Library> {
    match path.try_exists() {
        Ok(false) => bail!("App library {path:?} not found."),
        Err(e) => bail!("App library {path:?} not accessible: {e}"),
        _ => {}
    }
    let lib = {
        #[cfg(target_family = "unix")]
        {
            use libloading::os::unix::{Library as UnixLibrary, RTLD_GLOBAL, RTLD_NOW};
            unsafe { UnixLibrary::open(Some(path), RTLD_NOW | RTLD_GLOBAL).map(Library::from) }
        }
        #[cfg(target_family = "windows")]
        {
            unsafe { Library::new(path) }
        }
    };
    lib.with_context(|| format!("Failed to load app library {path:?}."))
}

fn with_temporarily_changed_working_directory<R>(
    new_dir: impl AsRef<Path>,
    f: impl FnOnce() -> R,
) -> R {
    let previous_dir = env::current_dir();
    let dir_change_was_successful = env::set_current_dir(new_dir).is_ok();
    let r = f();
    if dir_change_was_successful && let Ok(d) = previous_dir {
        let _ = env::set_current_dir(d);
    }
    r
}

fn prepare_app_start() {
    #[cfg(target_os = "macos")]
    {
        // This is only necessary and only considered by Flutter Engine when Flutter is compiled in
        // debug mode. In release mode, Flutter will work with AOT data embedded in the binary.
        let env_vars = [
            ("FLUTTER_ENGINE_SWITCHES", "3"),
            (
                "FLUTTER_ENGINE_SWITCH_1",
                "snapshot-asset-path=Contents/Frameworks/App.framework/Versions/A/Resources/flutter_assets",
            ),
            (
                "FLUTTER_ENGINE_SWITCH_2",
                "vm-snapshot-data=vm_snapshot_data",
            ),
            (
                "FLUTTER_ENGINE_SWITCH_3",
                "isolate-snapshot-data=isolate_snapshot_data",
            ),
        ];
        for (key, value) in env_vars {
            unsafe {
                env::set_var(key, value);
            }
        }
    }
}

/// The minimum version of the app API that the host (Helgobox) requires to properly
/// communicate with it when embedded (ignored when running externally via gRPC).
///
/// Keep this up to date!
///
/// This doesn't necessarily need to match the `HOST_API_VERSION`, it's too different things.
/// In practice, it might be equal or similar because host (plug-in) and app are developed tightly together.
pub const MIN_APP_API_VERSION: Version = Version::new(19, 0, 0);

#[cfg(not(feature = "playtime"))]
fn playtime_not_available() -> Result<(), Status> {
    Err(Status::not_found("Playtime feature not available"))
}

/// Returns whether we are currently being called from Dart (= the app).
///
/// ## Background
///
/// If we want to send something to the app (= invoke the native Dart callback), we MUST NOT do
/// it while we are being called from Dart (not in the same callstack)!!!
/// That's forbidden by the Dart VM and will lead to immediate abort. Instead, we must **defer**
/// the execution of that callback - it can be any thread! Just another callstack.
pub fn called_from_dart() -> bool {
    CALLED_FROM_DART.get()
}

/// If we are currently being called from Dart (in the main thread), this will defer execution of `op`
/// to the next main loop cycle. Otherwise, it will execute immediately.
pub fn defer_from_dart_callstack(op: impl FnOnce() + 'static) -> Result<(), &'static str> {
    if called_from_dart() {
        Global::task_support().do_later_in_main_thread_from_main_thread_asap(op)
    } else {
        op();
        Ok(())
    }
}

thread_local! {
    static CALLED_FROM_DART: Cell<bool> = const { Cell::new(false) };
}
