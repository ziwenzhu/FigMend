use std::mem::ManuallyDrop;
use std::path::{Path, PathBuf};
use std::ptr;
use std::sync::Mutex;
use std::sync::mpsc::{self, SyncSender};
use std::thread::{self, JoinHandle};

use windows::Win32::System::Com::{
    CLSCTX_LOCAL_SERVER, CLSIDFromProgID, COINIT_APARTMENTTHREADED, CoCreateInstance,
    CoInitializeEx, CoUninitialize, DISPATCH_METHOD, DISPPARAMS, EXCEPINFO, IDispatch, SAFEARRAY,
};
use windows::Win32::System::Ole::{
    GetActiveObject, SafeArrayCreateVector, SafeArrayDestroy, SafeArrayPutElement,
};
use windows::Win32::System::Variant::{VT_ARRAY, VT_VARIANT};
use windows::core::{BSTR, GUID, Interface, PCWSTR, VARIANT, w};

use crate::error::BridgeError;
use crate::transport::IllustratorTransport;

const LOCALE_USER_DEFAULT: u32 = 0x0400;

/// Configuration for the Windows native in-process STA COM Illustrator transport.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ComTransportOptions {
    /// If `true`, calls `CoCreateInstance(CLSCTX_LOCAL_SERVER)` to launch Illustrator when
    /// it is installed in the Windows Registry (`CLSIDFromProgID` succeeds) but not open.
    /// Set to `false` during `probe_illustrator()` so health checks never cold-start the GUI.
    pub launch_if_closed: bool,
}

impl Default for ComTransportOptions {
    fn default() -> Self {
        Self {
            launch_if_closed: true,
        }
    }
}

enum StaCommand {
    CheckRegistered {
        reply: SyncSender<bool>,
    },
    ExecuteJsx {
        jsx_path: PathBuf,
        request_path: PathBuf,
        response_path: PathBuf,
        launch_if_closed: bool,
        reply: SyncSender<Result<String, BridgeError>>,
    },
    Shutdown,
}

/// Native in-process Windows STA COM transport (`Illustrator.Application` -> `IDispatch::Invoke("DoJavaScriptFile")`).
///
/// Runs a dedicated background OS thread initialized with `COINIT_APARTMENTTHREADED`, eliminating
/// the ~800 ms cold-start overhead of spawning `powershell.exe` on every Illustrator call.
pub struct WindowsComTransport {
    options: ComTransportOptions,
    tx: Mutex<Option<mpsc::Sender<StaCommand>>>,
    worker: Mutex<Option<JoinHandle<()>>>,
}

impl std::fmt::Debug for WindowsComTransport {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("WindowsComTransport")
            .field("options", &self.options)
            .finish_non_exhaustive()
    }
}

impl Default for WindowsComTransport {
    fn default() -> Self {
        Self::new(ComTransportOptions::default())
    }
}

impl WindowsComTransport {
    /// Spawns the dedicated STA COM worker thread with the given options.
    #[must_use]
    pub fn new(options: ComTransportOptions) -> Self {
        let (tx, rx) = mpsc::channel::<StaCommand>();
        let handle = thread::Builder::new()
            .name("figmend-ai-sta-com".to_owned())
            .spawn(move || sta_worker_loop(rx))
            .expect("failed to spawn figmend-ai STA COM background thread");

        Self {
            options,
            tx: Mutex::new(Some(tx)),
            worker: Mutex::new(Some(handle)),
        }
    }

    fn send_cmd(&self, cmd: StaCommand) -> Result<(), BridgeError> {
        let guard = self.tx.lock().map_err(|_| BridgeError::Transport {
            detail: "STA COM transport mutex poisoned".to_owned(),
        })?;
        let Some(sender) = guard.as_ref() else {
            return Err(BridgeError::Transport {
                detail: "STA COM worker thread has already shut down".to_owned(),
            });
        };
        sender.send(cmd).map_err(|_| BridgeError::Transport {
            detail: "STA COM worker thread disconnected unexpectedly".to_owned(),
        })
    }
}

impl Drop for WindowsComTransport {
    fn drop(&mut self) {
        if let Ok(mut tx_slot) = self.tx.lock()
            && let Some(tx) = tx_slot.take()
        {
            let _ = tx.send(StaCommand::Shutdown);
        }
        if let Ok(mut worker_slot) = self.worker.lock()
            && let Some(handle) = worker_slot.take()
        {
            let _ = handle.join();
        }
    }
}

impl IllustratorTransport for WindowsComTransport {
    fn transport_name(&self) -> &'static str {
        "windows-sta-com"
    }

    fn execute_jsx_file(
        &self,
        jsx_path: &Path,
        request_path: &Path,
        response_path: &Path,
    ) -> Result<String, BridgeError> {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        self.send_cmd(StaCommand::ExecuteJsx {
            jsx_path: jsx_path.to_path_buf(),
            request_path: request_path.to_path_buf(),
            response_path: response_path.to_path_buf(),
            launch_if_closed: self.options.launch_if_closed,
            reply: reply_tx,
        })?;

        reply_rx.recv().map_err(|_| BridgeError::Transport {
            detail: "STA COM worker failed to send ExecuteJsx reply".to_owned(),
        })?
    }

    fn is_registered_on_system(&self) -> bool {
        let (reply_tx, reply_rx) = mpsc::sync_channel(1);
        if self
            .send_cmd(StaCommand::CheckRegistered { reply: reply_tx })
            .is_err()
        {
            return false;
        }
        reply_rx.recv().unwrap_or(false)
    }
}

/// RAII guard calling `CoUninitialize()` when the STA thread exits.
struct ComApartmentGuard {
    active: bool,
}

impl ComApartmentGuard {
    fn init_sta() -> Result<Self, BridgeError> {
        // SAFETY: Called once at the beginning of our dedicated private worker thread.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_err() {
            return Err(BridgeError::Transport {
                detail: format!("CoInitializeEx(COINIT_APARTMENTTHREADED) failed: {hr:?}"),
            });
        }
        Ok(Self { active: true })
    }
}

impl Drop for ComApartmentGuard {
    fn drop(&mut self) {
        if self.active {
            // SAFETY: Matches successful `CoInitializeEx` on this same OS thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn sta_worker_loop(rx: mpsc::Receiver<StaCommand>) {
    let com_guard = ComApartmentGuard::init_sta();

    while let Ok(cmd) = rx.recv() {
        match cmd {
            StaCommand::Shutdown => break,
            StaCommand::CheckRegistered { reply } => {
                let registered = com_guard.is_ok() && resolve_illustrator_clsid().is_ok();
                let _ = reply.send(registered);
            }
            StaCommand::ExecuteJsx {
                jsx_path,
                request_path,
                response_path,
                launch_if_closed,
                reply,
            } => {
                let outcome = match &com_guard {
                    Ok(_) => invoke_do_javascript_file(
                        &jsx_path,
                        &request_path,
                        &response_path,
                        launch_if_closed,
                    ),
                    Err(init_err) => Err(BridgeError::Transport {
                        detail: init_err.to_string(),
                    }),
                };
                let _ = reply.send(outcome);
            }
        }
    }
}

fn resolve_illustrator_clsid() -> Result<GUID, BridgeError> {
    // SAFETY: `w!("Illustrator.Application")` is a static null-terminated UTF-16 string literal.
    unsafe { CLSIDFromProgID(w!("Illustrator.Application")) }.map_err(|err| {
        BridgeError::IllustratorUnavailable {
            platform: "windows",
            detail: format!(
                "ProgID 'Illustrator.Application' is not registered in Windows COM ({err})"
            ),
        }
    })
}

fn connect_illustrator_dispatch(
    clsid: &GUID,
    launch_if_closed: bool,
) -> Result<IDispatch, BridgeError> {
    let mut active_unk = None;
    // SAFETY: Queries the Running Object Table (ROT) for an active Illustrator instance.
    if unsafe { GetActiveObject(clsid, None, &mut active_unk) }.is_ok()
        && let Some(unk) = active_unk
    {
        return unk
            .cast::<IDispatch>()
            .map_err(|err| BridgeError::Transport {
                detail: format!(
                    "Active Illustrator COM object does not implement IDispatch: {err}"
                ),
            });
    }

    if !launch_if_closed {
        return Err(BridgeError::IllustratorUnavailable {
            platform: "windows",
            detail: "Illustrator is installed in COM registry, but no running Illustrator instance is active".to_owned(),
        });
    }

    // SAFETY: Launches or attaches to out-of-process `Illustrator.Application` COM server.
    unsafe { CoCreateInstance::<_, IDispatch>(clsid, None, CLSCTX_LOCAL_SERVER) }.map_err(|err| {
        BridgeError::IllustratorUnavailable {
            platform: "windows",
            detail: format!("Failed to start Illustrator.Application via CoCreateInstance: {err}"),
        }
    })
}

/// Wraps an owned `*mut SAFEARRAY` (`VT_VARIANT`) into a `windows::core::VARIANT` (`VT_ARRAY | VT_VARIANT`),
/// whose `Drop` implementation calls `VariantClear` -> `SafeArrayDestroy`.
fn variant_from_safearray(psa: *mut SAFEARRAY) -> VARIANT {
    const {
        assert!(std::mem::size_of::<VARIANT>() >= 16);
    }
    let mut var = VARIANT::default();
    // SAFETY: `windows::core::VARIANT` is `#[repr(transparent)]` over Win32 `tagVARIANT`
    // (`vt: u16` at byte offset 0, union payload `parray: *mut SAFEARRAY` at byte offset 8).
    unsafe {
        let base = (&raw mut var).cast::<u8>();
        base.cast::<u16>().write(VT_ARRAY.0 | VT_VARIANT.0);
        base.add(8).cast::<*mut SAFEARRAY>().write(psa);
    }
    var
}

fn build_two_arg_safearray(arg0: &str, arg1: &str) -> Result<VARIANT, BridgeError> {
    // SAFETY: Creates a 1D `SAFEARRAY` of 2 `VARIANT` elements (`[0..=1]`).
    let psa = unsafe { SafeArrayCreateVector(VT_VARIANT, 0, 2) };
    if psa.is_null() {
        return Err(BridgeError::Transport {
            detail: "SafeArrayCreateVector(VT_VARIANT, 0, 2) returned null".to_owned(),
        });
    }

    for (idx, val) in [(0_i32, arg0), (1_i32, arg1)] {
        let elem = VARIANT::from(BSTR::from(val));
        // SAFETY: `psa` is a valid 2-element `VT_VARIANT` `SAFEARRAY`; `SafeArrayPutElement`
        // deep-copies `elem` via `VariantCopy` into slot `idx`.
        let put_res = unsafe {
            SafeArrayPutElement(psa, &idx, (&raw const elem).cast::<core::ffi::c_void>())
        };
        if let Err(err) = put_res {
            // SAFETY: Destroy `psa` before returning since it has not been wrapped in `VARIANT` yet.
            unsafe {
                let _ = SafeArrayDestroy(psa);
            }
            return Err(BridgeError::Transport {
                detail: format!("SafeArrayPutElement(index={idx}) failed: {err}"),
            });
        }
    }

    Ok(variant_from_safearray(psa))
}

fn invoke_do_javascript_file(
    jsx_path: &Path,
    request_path: &Path,
    response_path: &Path,
    launch_if_closed: bool,
) -> Result<String, BridgeError> {
    let clsid = resolve_illustrator_clsid()?;
    let dispatch = connect_illustrator_dispatch(&clsid, launch_if_closed)?;

    let method_name: PCWSTR = w!("DoJavaScriptFile");
    let mut dispid: i32 = 0;
    // SAFETY: Resolves the DISPID of `DoJavaScriptFile` on `Illustrator.Application`.
    unsafe {
        dispatch.GetIDsOfNames(
            &GUID::zeroed(),
            &method_name,
            1,
            LOCALE_USER_DEFAULT,
            &mut dispid,
        )
    }
    .map_err(|err| BridgeError::Transport {
        detail: format!("IDispatch::GetIDsOfNames('DoJavaScriptFile') failed: {err}"),
    })?;

    let jsx_str = jsx_path.to_string_lossy();
    let req_str = request_path.to_string_lossy();
    let resp_str = response_path.to_string_lossy();

    let arg_array_var = build_two_arg_safearray(&req_str, &resp_str)?;
    let jsx_file_var = VARIANT::from(BSTR::from(jsx_str.as_ref()));

    // COM `IDispatch::Invoke` expects `rgvarg` in reverse positional order:
    // `[param_1 (Arguments SAFEARRAY), param_0 (JavaScriptFile BSTR)]`.
    let mut raw_args = [arg_array_var, jsx_file_var];
    let dispparams = DISPPARAMS {
        rgvarg: raw_args.as_mut_ptr(),
        rgdispidNamedArgs: ptr::null_mut(),
        cArgs: 2,
        cNamedArgs: 0,
    };

    let mut result_var = VARIANT::default();
    let mut excep_info = EXCEPINFO::default();
    let mut arg_err: u32 = 0;

    // SAFETY: Invokes `DoJavaScriptFile(jsx_path, [req_path, resp_path])` synchronously on the STA thread.
    let invoke_res = unsafe {
        dispatch.Invoke(
            dispid,
            &GUID::zeroed(),
            LOCALE_USER_DEFAULT,
            DISPATCH_METHOD,
            &dispparams,
            Some(&mut result_var),
            Some(&mut excep_info),
            Some(&mut arg_err),
        )
    };

    if let Err(err) = invoke_res {
        let desc = excep_info.bstrDescription.to_string();
        let src = excep_info.bstrSource.to_string();
        let _ = ManuallyDrop::into_inner(excep_info.bstrSource);
        let _ = ManuallyDrop::into_inner(excep_info.bstrDescription);
        let _ = ManuallyDrop::into_inner(excep_info.bstrHelpFile);

        let extra = if !desc.is_empty() {
            format!(" ({src}: {desc})")
        } else {
            String::new()
        };
        return Err(BridgeError::Transport {
            detail: format!(
                "IDispatch::Invoke('DoJavaScriptFile') failed (arg_err={arg_err}): {err}{extra}"
            ),
        });
    }

    Ok(BSTR::try_from(&result_var)
        .map(|b| b.to_string())
        .unwrap_or_default())
}
