// SPDX-License-Identifier: GPL-3.0-or-later

//! Win32 notification-area (tray) icon and popup menu.
//!
//! A dedicated thread owns a hidden window and runs the Win32 message loop.
//! The shared [`TrayModel`] is read whenever the icon or menu needs to change,
//! and user actions are forwarded as [`TrayCommand`] values over a channel so
//! the message thread never blocks on application work.
//!
//! Icons are generated at runtime from the same solid-circle pixel data as the
//! Linux tray ([`icon_argb`]); no `.ico` resource, build script, or image
//! decoder is required.

use std::ffi::c_void;
use std::io;
use std::mem::size_of;
use std::sync::{Arc, Mutex, MutexGuard};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use crossbeam_channel::{Receiver, Sender};
use vrc_core::i18n::I18n;
use vrc_platform::PlatformError;
use vrc_platform::tray::{TrayBackend, TrayCommand, TrayLabels, TrayModel, TrayState, icon_argb};
use windows::Win32::Foundation::{
    ERROR_CLASS_ALREADY_EXISTS, GetLastError, HINSTANCE, HWND, LPARAM, LRESULT, WPARAM,
};
use windows::Win32::Graphics::Gdi::{
    BI_RGB, BITMAPINFO, CreateBitmap, CreateDIBSection, DIB_RGB_COLORS, HBITMAP, HGDIOBJ,
};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::UI::Shell::{
    NIF_ICON, NIF_INFO, NIF_MESSAGE, NIF_TIP, NIIF_ERROR, NIIF_INFO, NIIF_WARNING, NIM_ADD,
    NIM_DELETE, NIM_MODIFY, NOTIFYICONDATAW, Shell_NotifyIconW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    AppendMenuW, CreateIconIndirect, CreatePopupMenu, CreateWindowExW, DefWindowProcW, DestroyIcon,
    DestroyMenu, DispatchMessageW, GWLP_USERDATA, GetCursorPos, GetMessageW, GetSystemMetrics,
    GetWindowLongPtrW, HICON, HMENU, ICONINFO, MF_ENABLED, MF_GRAYED, MF_SEPARATOR, MF_STRING, MSG,
    PostMessageW, PostQuitMessage, RegisterClassW, RegisterWindowMessageW, SM_CXSMICON,
    SetForegroundWindow, SetWindowLongPtrW, TPM_NONOTIFY, TPM_RETURNCMD, TPM_RIGHTBUTTON,
    TrackPopupMenu, TranslateMessage, WINDOW_EX_STYLE, WINDOW_STYLE, WM_APP, WM_CLOSE,
    WM_CONTEXTMENU, WM_DESTROY, WM_LBUTTONUP, WM_NULL, WM_RBUTTONUP, WNDCLASS_STYLES, WNDCLASSW,
};
use windows::core::{BOOL, HSTRING, PCWSTR, w};

/// Notification-area icon identifier owned by this process.
const TRAY_ID: u32 = 1;

/// Message sent by `Shell_NotifyIconW` when the user clicks the tray icon.
const WM_TRAY_CALLBACK: u32 = WM_APP + 1;

/// Posted by [`WindowsTray::set_model`] after the shared model changes.
const WM_TRAY_MODEL: u32 = WM_APP + 2;

/// Posted by [`BalloonSender`] after a balloon is queued.
const WM_TRAY_WAKE: u32 = WM_APP + 3;

/// Window class name; the window is hidden and only receives tray messages.
const WINDOW_CLASS: PCWSTR = w!("VrcStreamRecorderTrayWindow");

/// Window title used for diagnostics only; the window is never shown.
const WINDOW_TITLE: PCWSTR = w!("VRC Stream Recorder");

/// How long a balloon stays visible, in milliseconds.
const BALLOON_TIMEOUT_MS: u32 = 10_000;

/// Menu identifiers for the tray popup.
const CMD_START: usize = 1;
const CMD_STOP: usize = 2;
const CMD_SETTINGS: usize = 3;
const CMD_OPEN_FOLDER: usize = 4;
const CMD_CHECK_UPDATE: usize = 5;
const CMD_QUIT: usize = 6;

/// Severity of a balloon notification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BalloonKind {
    /// Informational balloon (`NIIF_INFO`).
    Info,
    /// Warning balloon (`NIIF_WARNING`).
    Warning,
    /// Error balloon (`NIIF_ERROR`).
    Error,
}

impl BalloonKind {
    fn info_flags(self) -> windows::Win32::UI::Shell::NOTIFY_ICON_INFOTIP_FLAGS {
        match self {
            BalloonKind::Info => NIIF_INFO,
            BalloonKind::Warning => NIIF_WARNING,
            BalloonKind::Error => NIIF_ERROR,
        }
    }
}

/// Text and severity for one balloon notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Balloon {
    /// Short title shown in bold.
    pub title: String,
    /// Body text; an empty string shows the title only.
    pub text: String,
    /// Icon and sound used by the balloon.
    pub kind: BalloonKind,
}

impl Balloon {
    /// Build a balloon.
    pub fn new(title: impl Into<String>, text: impl Into<String>, kind: BalloonKind) -> Balloon {
        Balloon {
            title: title.into(),
            text: text.into(),
            kind,
        }
    }
}

/// A cheap, cloneable handle for showing balloons on the tray icon.
///
/// The sender queues the balloon and posts a wake message to the tray thread.
/// If the tray has already shut down, both steps fail silently.
#[derive(Debug, Clone)]
pub struct BalloonSender {
    events: Sender<TrayEvent>,
    hwnd: isize,
}

impl BalloonSender {
    /// Queue `balloon` for the tray thread.
    pub fn show(&self, balloon: Balloon) {
        if self.events.send(TrayEvent::Balloon(balloon)).is_ok() {
            post_message(self.hwnd, WM_TRAY_WAKE);
        }
    }

    fn post_model_changed(&self) {
        post_message(self.hwnd, WM_TRAY_MODEL);
    }
}

/// Internal message from UI-adjacent threads to the tray thread.
#[derive(Debug)]
enum TrayEvent {
    Balloon(Balloon),
}

/// Windows tray icon backed by a Win32 message-loop thread.
pub struct WindowsTray {
    model: Arc<Mutex<TrayModel>>,
    balloons: BalloonSender,
    thread: Option<JoinHandle<()>>,
}

impl WindowsTray {
    /// Spawn the tray thread and add the icon to the notification area.
    ///
    /// The call waits until the hidden window and the initial icon exist, so a
    /// returned value means the shell accepted the icon. A startup timeout
    /// detaches the thread instead of blocking the application indefinitely.
    pub fn new(
        model: Arc<Mutex<TrayModel>>,
        tx: Sender<TrayCommand>,
    ) -> Result<WindowsTray, PlatformError> {
        let (events_tx, events_rx) = crossbeam_channel::unbounded();
        let (ready_tx, ready_rx) = std::sync::mpsc::channel();

        let thread_model = Arc::clone(&model);
        let thread = thread::Builder::new()
            .name("windows-tray".to_owned())
            .spawn(move || tray_thread(thread_model, tx, events_rx, ready_tx))
            .map_err(PlatformError::Io)?;

        match ready_rx.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(hwnd)) => Ok(WindowsTray {
                model,
                balloons: BalloonSender {
                    events: events_tx,
                    hwnd,
                },
                thread: Some(thread),
            }),
            Ok(Err(err)) => {
                let _ = thread.join();
                Err(err)
            }
            Err(err) => {
                // The thread has not reported yet. Drop the handle (detach)
                // rather than risk hanging the caller; the thread exits with
                // the process if it eventually starts.
                Err(PlatformError::Io(io::Error::other(format!(
                    "system tray did not start: {err}"
                ))))
            }
        }
    }

    /// A handle that shows balloon notifications through this tray.
    pub fn balloon_sender(&self) -> BalloonSender {
        self.balloons.clone()
    }
}

impl TrayBackend for WindowsTray {
    fn set_model(&self, model: TrayModel) {
        {
            let mut shared = lock(&self.model);
            *shared = model;
        }
        self.balloons.post_model_changed();
    }
}

impl Drop for WindowsTray {
    fn drop(&mut self) {
        let Some(thread) = self.thread.take() else {
            return;
        };

        // WM_CLOSE is handled by the default window procedure, which destroys
        // the window and makes the message loop exit. WM_DESTROY removes the
        // icon before the thread finishes.
        post_message(self.balloons.hwnd, WM_CLOSE);
        let _ = thread.join();
    }
}

fn lock(model: &Mutex<TrayModel>) -> MutexGuard<'_, TrayModel> {
    model
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Localized menu labels for the active UI language.
pub fn tray_labels(i18n: &I18n) -> TrayLabels {
    TrayLabels {
        start: i18n.t("tray.start").to_owned(),
        stop: i18n.t("tray.stop").to_owned(),
        settings: i18n.t("tray.settings").to_owned(),
        open_folder: i18n.t("tray.open_folder").to_owned(),
        check_update: i18n.t("tray.check_update").to_owned(),
        quit: i18n.t("tray.quit").to_owned(),
    }
}

/// Post a message to the tray window. A missing window means the tray has
/// already ended, which is a normal shutdown race and therefore ignored.
fn post_message(hwnd: isize, message: u32) {
    if hwnd == 0 {
        return;
    }
    // SAFETY: `hwnd` was produced by `CreateWindowExW` on the tray thread and
    // remains valid until that thread destroys the window. PostMessage is
    // explicitly safe to call from other threads; a stale handle makes it
    // fail, which is ignored.
    unsafe {
        let _ = PostMessageW(
            Some(HWND(hwnd as *mut c_void)),
            message,
            WPARAM(0),
            LPARAM(0),
        );
    }
}

/// One entry in the pure menu description used by rendering and tests.
#[derive(Debug, Clone, PartialEq, Eq)]
enum MenuEntry {
    Action {
        label: String,
        enabled: bool,
        command: TrayCommand,
    },
    Separator,
}

/// Build the menu from the shared model.
///
/// The order and enable rules match the Linux tray so the two platforms expose
/// the same actions. The update label falls back to the generic check-update
/// label when no update is known.
fn menu_entries(model: &TrayModel) -> Vec<MenuEntry> {
    let labels = &model.labels;
    let update_label = model
        .update_label
        .clone()
        .unwrap_or_else(|| labels.check_update.clone());

    vec![
        MenuEntry::Action {
            label: labels.start.clone(),
            enabled: model.can_start,
            command: TrayCommand::Start,
        },
        MenuEntry::Action {
            label: labels.stop.clone(),
            enabled: model.can_stop,
            command: TrayCommand::Stop,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            label: labels.settings.clone(),
            enabled: true,
            command: TrayCommand::OpenSettings,
        },
        MenuEntry::Action {
            label: labels.open_folder.clone(),
            enabled: true,
            command: TrayCommand::OpenFolder,
        },
        MenuEntry::Action {
            label: update_label,
            enabled: true,
            command: TrayCommand::CheckUpdate,
        },
        MenuEntry::Separator,
        MenuEntry::Action {
            label: labels.quit.clone(),
            enabled: true,
            command: TrayCommand::Quit,
        },
    ]
}

fn command_id(command: TrayCommand) -> usize {
    match command {
        TrayCommand::Start => CMD_START,
        TrayCommand::Stop => CMD_STOP,
        TrayCommand::OpenSettings => CMD_SETTINGS,
        TrayCommand::OpenFolder => CMD_OPEN_FOLDER,
        TrayCommand::CheckUpdate => CMD_CHECK_UPDATE,
        TrayCommand::Quit => CMD_QUIT,
    }
}

fn command_for_id(id: i32) -> Option<TrayCommand> {
    match id as usize {
        CMD_START => Some(TrayCommand::Start),
        CMD_STOP => Some(TrayCommand::Stop),
        CMD_SETTINGS => Some(TrayCommand::OpenSettings),
        CMD_OPEN_FOLDER => Some(TrayCommand::OpenFolder),
        CMD_CHECK_UPDATE => Some(TrayCommand::CheckUpdate),
        CMD_QUIT => Some(TrayCommand::Quit),
        _ => None,
    }
}

/// Copy a UTF-8 string into a fixed UTF-16 buffer, truncating on a code-point
/// boundary and always zero-terminating.
fn wide<const N: usize>(text: &str) -> [u16; N] {
    let mut buffer = [0u16; N];
    if N == 0 {
        return buffer;
    }
    for (slot, unit) in buffer.iter_mut().zip(text.encode_utf16()).take(N - 1) {
        *slot = unit;
    }
    buffer
}

fn tooltip(model: &TrayModel) -> String {
    match model.recording_time.as_deref() {
        Some(time) if !time.is_empty() => format!("{} ({time})", model.state_label),
        _ => model.state_label.clone(),
    }
}

/// Three generated icons, one per visual tray state.
struct TrayIcons {
    idle: HICON,
    recording: HICON,
    error: HICON,
}

impl TrayIcons {
    fn create() -> Result<TrayIcons, PlatformError> {
        let mut icons = TrayIcons {
            idle: HICON::default(),
            recording: HICON::default(),
            error: HICON::default(),
        };
        icons.idle = create_icon(TrayState::Idle)?;
        icons.recording = create_icon(TrayState::Recording)?;
        icons.error = create_icon(TrayState::Error)?;
        Ok(icons)
    }

    fn for_state(&self, state: TrayState) -> HICON {
        match state {
            TrayState::Idle => self.idle,
            TrayState::Recording => self.recording,
            TrayState::Error => self.error,
        }
    }
}

impl Drop for TrayIcons {
    fn drop(&mut self) {
        for icon in [self.idle, self.recording, self.error] {
            if !icon.is_invalid() {
                // SAFETY: the handle is owned by this struct and is destroyed
                // exactly once.
                unsafe {
                    let _ = DestroyIcon(icon);
                }
            }
        }
    }
}

/// Create a 32-bit icon from the shared solid-circle pixel generator.
///
/// The color bitmap uses BGRA byte order (the reverse of [`icon_argb`]), and
/// the monochrome mask is all zeroes so the alpha channel controls
/// transparency.
fn create_icon(state: TrayState) -> Result<HICON, PlatformError> {
    // SAFETY: GetSystemMetrics has no preconditions.
    let metric = unsafe { GetSystemMetrics(SM_CXSMICON) };
    let size = u32::try_from(metric).unwrap_or(16).clamp(16, 64);
    let argb = icon_argb(state, size);

    let mut pixels = vec![0u8; argb.len()];
    for pixel in 0..(size * size) as usize {
        let offset = pixel * 4;
        // icon_argb yields A, R, G, B; a DIB expects B, G, R, A.
        pixels[offset] = argb[offset + 3];
        pixels[offset + 1] = argb[offset + 2];
        pixels[offset + 2] = argb[offset + 1];
        pixels[offset + 3] = argb[offset];
    }

    let mut info = BITMAPINFO::default();
    info.bmiHeader.biSize = size_of::<windows::Win32::Graphics::Gdi::BITMAPINFOHEADER>() as u32;
    info.bmiHeader.biWidth = size as i32;
    // Negative height requests a top-down DIB, matching the pixel row order
    // produced by icon_argb.
    info.bmiHeader.biHeight = -(size as i32);
    info.bmiHeader.biPlanes = 1;
    info.bmiHeader.biBitCount = 32;
    info.bmiHeader.biCompression = BI_RGB.0;

    let mut bits: *mut c_void = std::ptr::null_mut();
    // SAFETY: `info` is a valid BITMAPINFO, `bits` receives the pixel pointer,
    // and the returned bitmap is released below.
    let color = unsafe {
        CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).map_err(|err| {
            PlatformError::Io(io::Error::other(format!(
                "failed to create tray icon bitmap: {err}"
            )))
        })?
    };

    if bits.is_null() {
        destroy_bitmap(color);
        return Err(PlatformError::Io(io::Error::other(
            "tray icon bitmap has no pixel storage",
        )));
    }

    // SAFETY: CreateDIBSection returned a writable buffer of exactly
    // `size * size * 4` bytes, which is the length of `pixels`.
    unsafe {
        std::ptr::copy_nonoverlapping(pixels.as_ptr(), bits.cast::<u8>(), pixels.len());
    }

    // A 1bpp AND mask uses two bytes per 16 pixels and must be zero so the
    // icon's alpha channel is used instead of a hard mask.
    let mask_stride = (size as usize).div_ceil(16) * 2;
    let mask_bytes = vec![0u8; mask_stride * size as usize];
    // SAFETY: `mask_bytes` outlives the call and has the required size.
    let mask = unsafe {
        CreateBitmap(
            size as i32,
            size as i32,
            1,
            1,
            Some(mask_bytes.as_ptr().cast()),
        )
    };
    if mask.is_invalid() {
        destroy_bitmap(color);
        return Err(PlatformError::Io(io::Error::last_os_error()));
    }

    let icon_info = ICONINFO {
        fIcon: BOOL::from(true),
        xHotspot: 0,
        yHotspot: 0,
        hbmMask: mask,
        hbmColor: color,
    };

    // SAFETY: CreateIconIndirect copies the supplied bitmaps into the icon;
    // both bitmaps are deleted immediately afterwards.
    let icon = unsafe { CreateIconIndirect(&icon_info) }.map_err(|err| {
        destroy_bitmap(color);
        destroy_bitmap(mask);
        PlatformError::Io(io::Error::other(format!(
            "failed to create tray icon: {err}"
        )))
    })?;

    destroy_bitmap(color);
    destroy_bitmap(mask);
    Ok(icon)
}

fn destroy_bitmap(bitmap: HBITMAP) {
    if !bitmap.is_invalid() {
        // SAFETY: the bitmap handle is owned by the caller and is released
        // exactly once.
        unsafe {
            let _ = windows::Win32::Graphics::Gdi::DeleteObject(HGDIOBJ(bitmap.0));
        }
    }
}

/// State owned by the tray window procedure. It lives on the tray thread and
/// is attached to the window through `GWLP_USERDATA`.
struct WindowState {
    hwnd: HWND,
    model: Arc<Mutex<TrayModel>>,
    commands: Sender<TrayCommand>,
    events: Receiver<TrayEvent>,
    icons: TrayIcons,
    icon_added: bool,
    taskbar_created: u32,
}

impl WindowState {
    fn notify_data(&self) -> NOTIFYICONDATAW {
        NOTIFYICONDATAW {
            cbSize: size_of::<NOTIFYICONDATAW>() as u32,
            hWnd: self.hwnd,
            uID: TRAY_ID,
            ..Default::default()
        }
    }

    fn add_icon(&mut self) -> Result<(), PlatformError> {
        let model = lock(&self.model).clone();
        let mut data = self.notify_data();
        data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP;
        data.uCallbackMessage = WM_TRAY_CALLBACK;
        data.hIcon = self.icons.for_state(model.state);
        data.szTip = wide::<128>(&tooltip(&model));

        // SAFETY: `data` describes this window's icon and lives through the
        // call.
        if unsafe { Shell_NotifyIconW(NIM_ADD, &data) }.as_bool() {
            self.icon_added = true;
            Ok(())
        } else {
            Err(PlatformError::Io(io::Error::last_os_error()))
        }
    }

    fn remove_icon(&mut self) {
        if !self.icon_added {
            return;
        }
        let data = self.notify_data();
        // SAFETY: the icon was added by `add_icon` with the same identifier.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_DELETE, &data);
        }
        self.icon_added = false;
    }

    /// Re-read the shared model and update the icon and tooltip in place.
    fn refresh(&mut self) {
        if !self.icon_added {
            return;
        }
        let model = lock(&self.model).clone();
        let mut data = self.notify_data();
        data.uFlags = NIF_ICON | NIF_TIP;
        data.hIcon = self.icons.for_state(model.state);
        data.szTip = wide::<128>(&tooltip(&model));
        // SAFETY: `data` targets the icon installed by `add_icon`.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn drain_events(&mut self) {
        while let Ok(TrayEvent::Balloon(balloon)) = self.events.try_recv() {
            self.show_balloon(&balloon);
        }
    }

    fn show_balloon(&mut self, balloon: &Balloon) {
        if !self.icon_added {
            return;
        }
        let mut data = self.notify_data();
        data.uFlags = NIF_INFO;
        data.dwInfoFlags = balloon.kind.info_flags();
        data.szInfoTitle = wide::<64>(&balloon.title);
        data.szInfo = wide::<256>(&balloon.text);
        // SAFETY: the union field is the documented timeout field for
        // NOTIFYICONDATAW; any value is valid.
        data.Anonymous.uTimeout = BALLOON_TIMEOUT_MS;
        // SAFETY: `data` targets the icon installed by `add_icon`.
        unsafe {
            let _ = Shell_NotifyIconW(NIM_MODIFY, &data);
        }
    }

    fn send_command(&self, command: TrayCommand) {
        // Match the Linux tray: a full or disconnected command queue drops the
        // action instead of blocking the window procedure.
        let _ = self.commands.try_send(command);
    }

    fn show_menu(&self) {
        let model = lock(&self.model).clone();
        // SAFETY: CreatePopupMenu allocates a menu owned by this function.
        let menu: HMENU = match unsafe { CreatePopupMenu() } {
            Ok(menu) => menu,
            Err(_) => return,
        };

        for entry in menu_entries(&model) {
            match entry {
                MenuEntry::Separator => {
                    // SAFETY: appending to a menu allocated above.
                    unsafe {
                        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
                    }
                }
                MenuEntry::Action {
                    label,
                    enabled,
                    command,
                } => {
                    let text = HSTRING::from(label);
                    let flags = MF_STRING | if enabled { MF_ENABLED } else { MF_GRAYED };
                    // SAFETY: `text` lives through the call and the menu is
                    // owned by this function.
                    unsafe {
                        let _ = AppendMenuW(menu, flags, command_id(command), &text);
                    }
                }
            }
        }

        let mut point = windows::Win32::Foundation::POINT::default();
        // SAFETY: `point` is a valid output parameter.
        if unsafe { GetCursorPos(&mut point) }.is_ok() {
            // The window must be foreground for the popup to close when the
            // user clicks elsewhere.
            // SAFETY: `self.hwnd` is this thread's hidden window.
            unsafe {
                let _ = SetForegroundWindow(self.hwnd);
            }
            // SAFETY: the menu lives through the call; TPM_RETURNCMD returns
            // the selected identifier instead of posting WM_COMMAND.
            let selected = unsafe {
                TrackPopupMenu(
                    menu,
                    TPM_RIGHTBUTTON | TPM_RETURNCMD | TPM_NONOTIFY,
                    point.x,
                    point.y,
                    None,
                    self.hwnd,
                    None,
                )
            };
            let command = if selected.as_bool() {
                command_for_id(selected.0)
            } else {
                None
            };
            if let Some(command) = command {
                self.send_command(command);
            }
            // Documented workaround for a menu that would otherwise stay
            // visible after the click.
            // SAFETY: posts a harmless message to this thread's window.
            unsafe {
                let _ = PostMessageW(Some(self.hwnd), WM_NULL, WPARAM(0), LPARAM(0));
            }
        }

        // SAFETY: the menu is no longer used and is owned by this function.
        unsafe {
            let _ = DestroyMenu(menu);
        }
    }
}

impl Drop for WindowState {
    fn drop(&mut self) {
        self.remove_icon();
    }
}

unsafe fn state_for_window(hwnd: HWND) -> *mut WindowState {
    // SAFETY: the caller guarantees the window is valid; the stored pointer is
    // either null or a live Box<WindowState> owned by this window.
    unsafe { GetWindowLongPtrW(hwnd, GWLP_USERDATA) as *mut WindowState }
}

unsafe fn with_state<R>(hwnd: HWND, f: impl FnOnce(&mut WindowState) -> R) -> Option<R> {
    // SAFETY: the pointer was installed by `tray_thread` and is cleared before
    // the Box is dropped; message handling is single-threaded on the tray
    // thread.
    let pointer = unsafe { state_for_window(hwnd) };
    if pointer.is_null() {
        None
    } else {
        Some(f(unsafe { &mut *pointer }))
    }
}

unsafe extern "system" fn window_proc(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
) -> LRESULT {
    match message {
        WM_TRAY_CALLBACK => {
            // The legacy (version 0) callback carries the mouse message in
            // lParam; no NIM_SETVERSION call changes this contract.
            match lparam.0 as u32 {
                WM_LBUTTONUP => {
                    // SAFETY: state is accessed only on the tray thread.
                    unsafe {
                        with_state(hwnd, |state| state.send_command(TrayCommand::OpenSettings));
                    }
                }
                WM_RBUTTONUP | WM_CONTEXTMENU => {
                    // SAFETY: state is accessed only on the tray thread.
                    unsafe {
                        with_state(hwnd, |state| state.show_menu());
                    }
                }
                _ => {}
            }
            LRESULT(0)
        }
        WM_TRAY_MODEL => {
            // SAFETY: state is accessed only on the tray thread.
            unsafe {
                with_state(hwnd, WindowState::refresh);
            }
            LRESULT(0)
        }
        WM_TRAY_WAKE => {
            // SAFETY: state is accessed only on the tray thread.
            unsafe {
                with_state(hwnd, WindowState::drain_events);
            }
            LRESULT(0)
        }
        WM_DESTROY => {
            // SAFETY: take ownership of the Box exactly once and clear the
            // window slot before dropping it.
            unsafe {
                let pointer = state_for_window(hwnd);
                if !pointer.is_null() {
                    let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
                    drop(Box::from_raw(pointer));
                }
            }
            // SAFETY: ends this thread's message loop.
            unsafe {
                PostQuitMessage(0);
            }
            LRESULT(0)
        }
        _ => {
            // Explorer restarts broadcast a registered "TaskbarCreated"
            // message; re-add the icon so the tray survives the restart.
            // SAFETY: state is accessed only on the tray thread.
            let re_added = unsafe {
                with_state(hwnd, |state| {
                    if state.taskbar_created != 0 && message == state.taskbar_created {
                        state.icon_added = false;
                        let _ = state.add_icon();
                        true
                    } else {
                        false
                    }
                })
            };
            if re_added == Some(true) {
                return LRESULT(0);
            }
            // SAFETY: unhandled messages go to the system default procedure.
            unsafe { DefWindowProcW(hwnd, message, wparam, lparam) }
        }
    }
}

fn tray_thread(
    model: Arc<Mutex<TrayModel>>,
    commands: Sender<TrayCommand>,
    events: Receiver<TrayEvent>,
    ready: std::sync::mpsc::Sender<Result<isize, PlatformError>>,
) {
    let hwnd = match unsafe { create_hidden_window() } {
        Ok(hwnd) => hwnd,
        Err(err) => {
            let _ = ready.send(Err(err));
            return;
        }
    };

    let icons = match TrayIcons::create() {
        Ok(icons) => icons,
        Err(err) => {
            // SAFETY: the window is not visible and has no state attached.
            unsafe {
                let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
            }
            let _ = ready.send(Err(err));
            return;
        }
    };

    // SAFETY: RegisterWindowMessageW is safe to call with a static string.
    let taskbar_created = unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) };
    let mut state = Box::new(WindowState {
        hwnd,
        model,
        commands,
        events,
        icons,
        icon_added: false,
        taskbar_created,
    });

    if let Err(err) = state.add_icon() {
        // SAFETY: the window has no attached state yet.
        unsafe {
            let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
        }
        let _ = ready.send(Err(err));
        return;
    }

    // SAFETY: transfers ownership of the state to the window procedure. The
    // pointer is cleared and the Box reclaimed in WM_DESTROY.
    unsafe {
        SetWindowLongPtrW(hwnd, GWLP_USERDATA, Box::into_raw(state) as isize);
    }

    let _ = ready.send(Ok(hwnd.0 as isize));

    let mut message = MSG::default();
    loop {
        // SAFETY: `message` is a valid MSG output buffer; a null window filter
        // retrieves messages for all windows on this thread.
        let result = unsafe { GetMessageW(&mut message, None, 0, 0) };
        if result.0 <= 0 {
            break;
        }
        // SAFETY: standard message dispatch for the message just retrieved.
        unsafe {
            let _ = TranslateMessage(&message);
            DispatchMessageW(&message);
        }
    }

    // If the loop ended without WM_DESTROY (for example an error from
    // GetMessageW), reclaim the state and destroy the window here.
    // SAFETY: the pointer is null after WM_DESTROY and otherwise still owned
    // by this thread.
    unsafe {
        let pointer = state_for_window(hwnd);
        if !pointer.is_null() {
            let _ = SetWindowLongPtrW(hwnd, GWLP_USERDATA, 0);
            drop(Box::from_raw(pointer));
        }
        let _ = windows::Win32::UI::WindowsAndMessaging::DestroyWindow(hwnd);
    }
}

unsafe fn create_hidden_window() -> Result<HWND, PlatformError> {
    // SAFETY: requesting the module handle has no preconditions.
    let module = unsafe { GetModuleHandleW(PCWSTR::null()) }.map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "failed to get the application module: {err}"
        )))
    })?;
    let instance = HINSTANCE(module.0);

    let class = WNDCLASSW {
        style: WNDCLASS_STYLES(0),
        lpfnWndProc: Some(window_proc),
        hInstance: instance,
        lpszClassName: WINDOW_CLASS,
        ..Default::default()
    };

    // SAFETY: `class` is fully initialized and the class name is static.
    let atom = unsafe { RegisterClassW(&class) };
    if atom == 0 {
        // SAFETY: reading the last error after a failed Win32 call.
        let error = unsafe { GetLastError() };
        if error != ERROR_CLASS_ALREADY_EXISTS {
            return Err(PlatformError::Io(io::Error::other(format!(
                "failed to register the tray window class: {}",
                io::Error::from_raw_os_error(error.0 as i32)
            ))));
        }
    }

    // A normal top-level window without WS_VISIBLE is used instead of a
    // message-only window so TrackPopupMenu can own the foreground properly.
    // SAFETY: the class is registered and every parameter is valid.
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0),
            WINDOW_CLASS,
            WINDOW_TITLE,
            WINDOW_STYLE(0),
            0,
            0,
            0,
            0,
            None,
            None,
            Some(instance),
            None,
        )
    }
    .map_err(|err| {
        PlatformError::Io(io::Error::other(format!(
            "failed to create the tray window: {err}"
        )))
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use vrc_core::config::Language;
    use vrc_platform::tray::{TrayLabels, TrayModel};

    fn action(label: &str, enabled: bool, command: TrayCommand) -> MenuEntry {
        MenuEntry::Action {
            label: label.to_owned(),
            enabled,
            command,
        }
    }

    fn find(spec: &[MenuEntry], command: TrayCommand) -> &MenuEntry {
        spec.iter()
            .find(|entry| matches!(entry, MenuEntry::Action { command: c, .. } if *c == command))
            .unwrap_or_else(|| panic!("missing {command:?} entry"))
    }

    fn label_and_enabled(entry: &MenuEntry) -> (&str, bool) {
        match entry {
            MenuEntry::Action { label, enabled, .. } => (label.as_str(), *enabled),
            MenuEntry::Separator => panic!("expected an action entry"),
        }
    }

    #[test]
    fn tray_model_enables_correct_items() {
        let idle = TrayModel::idle("Idle");
        assert!(idle.can_start && !idle.can_stop);
        let rec = TrayModel::recording("Recording", "00:00:10");
        assert!(!rec.can_start && rec.can_stop);
    }

    #[test]
    fn tray_labels_follow_the_locale() {
        assert_eq!(
            tray_labels(&I18n::new(Language::Ja)),
            TrayLabels {
                start: "録画を開始".to_owned(),
                stop: "録画を停止".to_owned(),
                settings: "設定...".to_owned(),
                open_folder: "録画フォルダーを開く".to_owned(),
                check_update: "アップデートを確認...".to_owned(),
                quit: "終了".to_owned(),
            }
        );
        assert_eq!(
            tray_labels(&I18n::new(Language::En)).start,
            "Start Recording"
        );
    }

    #[test]
    fn menu_entries_order_and_map_commands() {
        let spec = menu_entries(&TrayModel::idle("Idle"));
        assert_eq!(
            spec,
            vec![
                action("Start Recording", true, TrayCommand::Start),
                action("Stop Recording", false, TrayCommand::Stop),
                MenuEntry::Separator,
                action("Settings...", true, TrayCommand::OpenSettings),
                action("Open Recordings Folder", true, TrayCommand::OpenFolder),
                action("Check for Updates...", true, TrayCommand::CheckUpdate),
                MenuEntry::Separator,
                action("Quit", true, TrayCommand::Quit),
            ]
        );
    }

    #[test]
    fn menu_entries_enable_stop_only_while_recording() {
        let recording = menu_entries(&TrayModel::recording("Recording", "00:00:42"));
        assert_eq!(
            label_and_enabled(find(&recording, TrayCommand::Start)),
            ("Start Recording", false)
        );
        assert_eq!(
            label_and_enabled(find(&recording, TrayCommand::Stop)),
            ("Stop Recording", true)
        );

        let error = menu_entries(&TrayModel::error("Error"));
        assert_eq!(
            label_and_enabled(find(&error, TrayCommand::Start)),
            ("Start Recording", true)
        );
        assert_eq!(
            label_and_enabled(find(&error, TrayCommand::Stop)),
            ("Stop Recording", false)
        );
    }

    #[test]
    fn menu_entries_prefer_the_update_label() {
        let updated = TrayModel::idle("Idle").with_update_label("アップデートがあります");
        let spec = menu_entries(&updated);
        assert_eq!(
            label_and_enabled(find(&spec, TrayCommand::CheckUpdate)),
            ("アップデートがあります", true)
        );
    }

    #[test]
    fn menu_entries_use_localized_labels() {
        let labels = TrayLabels {
            start: "録画開始".to_owned(),
            stop: "録画停止".to_owned(),
            settings: "設定を開く".to_owned(),
            open_folder: "保存先フォルダを開く".to_owned(),
            check_update: "アップデートを確認".to_owned(),
            quit: "終了".to_owned(),
        };
        let spec = menu_entries(&TrayModel::idle("待機中").with_labels(labels));
        assert_eq!(
            label_and_enabled(find(&spec, TrayCommand::OpenSettings)),
            ("設定を開く", true)
        );
        assert_eq!(
            label_and_enabled(find(&spec, TrayCommand::OpenFolder)),
            ("保存先フォルダを開く", true)
        );
    }

    #[test]
    fn command_ids_round_trip() {
        for command in [
            TrayCommand::Start,
            TrayCommand::Stop,
            TrayCommand::OpenSettings,
            TrayCommand::OpenFolder,
            TrayCommand::CheckUpdate,
            TrayCommand::Quit,
        ] {
            assert_eq!(command_for_id(command_id(command) as i32), Some(command));
        }
        assert_eq!(command_for_id(0), None);
        assert_eq!(command_for_id(99), None);
    }

    #[test]
    fn tooltip_includes_recording_time() {
        assert_eq!(tooltip(&TrayModel::idle("Idle")), "Idle");
        assert_eq!(
            tooltip(&TrayModel::recording("Recording", "00:01:02")),
            "Recording (00:01:02)"
        );
    }

    #[test]
    fn wide_buffers_are_terminated_and_truncated() {
        let text = wide::<8>("abcdefghij");
        assert_eq!(
            text[..7],
            [
                b'a' as u16,
                b'b' as u16,
                b'c' as u16,
                b'd' as u16,
                b'e' as u16,
                b'f' as u16,
                b'g' as u16
            ]
        );
        assert_eq!(text[7], 0);
    }

    #[test]
    fn balloon_kinds_map_to_distinct_info_flags() {
        assert_eq!(BalloonKind::Info.info_flags(), NIIF_INFO);
        assert_eq!(BalloonKind::Warning.info_flags(), NIIF_WARNING);
        assert_eq!(BalloonKind::Error.info_flags(), NIIF_ERROR);
    }

    #[test]
    fn windows_tray_is_send_and_sync() {
        fn assert_send_sync<T: Send + Sync>() {}
        assert_send_sync::<WindowsTray>();
    }
}
