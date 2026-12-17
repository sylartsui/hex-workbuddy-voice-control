//! Labs › WorkBuddy voice control: focus WorkBuddy's chat input before a
//! dictation starts, so the transcript Hex pastes on release lands in that
//! input box wherever the shortcut was pressed.
//!
//! Gated by `crate::labs::workbuddy_voice_control()` and Windows-only. Uses the
//! same `windows` crate UI Automation COM apartment pattern as
//! [`super::context`], and touches no fixed coordinates: the input box is
//! found as a wide Edit element in the left half of the WorkBuddy window and
//! focused with `SetFocus`.

use std::thread;
use std::time::Duration;

use windows::Win32::Foundation::{FALSE, HWND, LPARAM, RECT, TRUE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
    TreeScope_Children, UIA_EditControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetForegroundWindow, GetWindowRect, GetWindowTextLengthW,
    GetWindowTextW, GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::BOOL;

/// Default window title substring used to find WorkBuddy. Overridable through
/// the `labs.workbuddy_window_title` settings key.
pub(crate) const DEFAULT_WINDOW_TITLE: &str = "WorkBuddy";

/// Spawns the focus work on its own thread so a slow UIA walk never stalls the
/// dictation loop. The short delay is covered by the person starting to speak
/// before they release the shortcut. When the window or its input box can't
/// be found, tells the user with a message box instead of failing silently.
pub(crate) fn focus_async(window_title: String) {
    thread::spawn(move || {
        if focus(&window_title).is_none() {
            notify_input_not_found(&window_title);
        }
    });
}

/// A Windows message box telling the user why their WorkBuddy dictation had
/// nowhere to land. Kept on the worker thread: it must never block the
/// dictation loop, and its strings are plain UTF-16 that outlive the call.
fn notify_input_not_found(window_title: &str) {
    use windows::Win32::UI::WindowsAndMessaging::{MB_ICONWARNING, MB_OK, MessageBoxW};
    let wide = |text: &str| {
        text.encode_utf16()
            .chain(std::iter::once(0))
            .collect::<Vec<u16>>()
    };
    let title = wide("Hex - WorkBuddy voice control");
    let text = wide(&format!(
        "Couldn't find the {window_title} input box.\n\nOpen WorkBuddy and make sure its chat input is visible, then try again."
    ));
    // SAFETY: both strings are NUL-terminated UTF-16 buffers that live for the call.
    unsafe {
        MessageBoxW(
            None,
            windows::core::PCWSTR(text.as_ptr()),
            windows::core::PCWSTR(title.as_ptr()),
            MB_OK | MB_ICONWARNING,
        );
    }
}

/// Brings WorkBuddy forward and puts the text caret in its chat input.
fn focus(window_title: &str) -> Option<()> {
    // COM is initialized on this thread below, before any UIA call.
    let com = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) }.ok();
    let result = focus_inner(window_title);
    if com.is_ok() {
        unsafe { CoUninitialize() };
    }
    result
}

fn focus_inner(window_title: &str) -> Option<()> {
    let hwnd = find_window(window_title)?;
    activate(hwnd);
    // Electron exposes its accessibility tree only after it has been touched;
    // give the window a beat to settle after activation.
    thread::sleep(Duration::from_millis(250));

    // The WorkBuddy window can live on any monitor. Screen coordinates alone
    // are meaningless there (a window on the second monitor starts at x=1920
    // or negative x), so build every test in *window-relative* coordinates.
    let mut window = RECT {
        left: 0,
        top: 0,
        right: 0,
        bottom: 0,
    };
    unsafe { GetWindowRect(hwnd, &mut window) }.ok()?;
    let window_left = window.left;
    let window_width = (window.right - window.left).max(1);

    // COM is initialized on this thread; plain UIA COM calls.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        // UIA's GetChildren() is FindAll(TreeScope_Children, trueCondition).
        let true_condition: IUIAutomationCondition = automation.CreateTrueCondition().ok()?;

        // Electron/Chromium builds its accessibility tree lazily: a plain
        // FindAll(Descendants) often returns the shallow shell with no edits.
        // Walking children level by level *touches* each element and is what
        // wakes the tree (the standalone helper uses the same technique).
        // Keep the widest, lowest wide Edit in the left (chat) half.
        let mut best: Option<(IUIAutomationElement, i32)> = None;
        for _ in 0..4 {
            best = None;
            let root = automation.ElementFromHandle(hwnd).ok()?;
            let mut stack: Vec<IUIAutomationElement> = vec![root];
            let mut touched = 0_usize;
            while let Some(element) = stack.pop() {
                touched += 1;
                if touched > 8000 {
                    break;
                }
                // Only Edit controls can hold the caret.
                let is_edit = element
                    .CurrentControlType()
                    .map(|t| t == UIA_EditControlTypeId)
                    .unwrap_or(false);
                // Collect this element's rectangle before descending.
                if is_edit
                    && let Ok(RECT {
                        left,
                        top,
                        right,
                        bottom,
                    }) = element.CurrentBoundingRectangle()
                {
                    let width = right - left;
                    let height = bottom - top;
                    // Where this Edit sits inside the window, independent of
                    // which monitor the window is on. A hardcoded screen x
                    // (e.g. 1100) silently fails on a second monitor whose
                    // coordinates start at 1920 (or go negative on a left one).
                    let relative_left = left - window_left;
                    // The chat composer: a wide, reasonably tall Edit in the
                    // left portion of the window, excluding the right-hand
                    // code editor. Keep the lowest such Edit (the composer).
                    if width > 400
                        && height > 30
                        && relative_left < window_width * 3 / 5
                        && best
                            .as_ref()
                            .is_none_or(|(_, best_top)| top > *best_top)
                    {
                        best = Some((element.clone(), top));
                    }
                }
                if let Ok(children) = element.FindAll(TreeScope_Children, &true_condition) {
                    let n = children.Length().unwrap_or(0);
                    for index in 0..n {
                        if let Ok(child) = children.GetElement(index) {
                            stack.push(child);
                        }
                    }
                }
            }
            if best.is_some() {
                break;
            }
            thread::sleep(Duration::from_millis(500));
        }

        let (element, _) = best?;
        element.SetFocus().ok()?;
        Some(())
    }
}

fn find_window(title: &str) -> Option<HWND> {
    let wide: Vec<u16> = title.encode_utf16().chain(std::iter::once(0)).collect();
    // SAFETY: null-terminated UTF-16 text; only read on match.
    if let Ok(exact) = unsafe { FindWindowW(None, windows::core::PCWSTR(wide.as_ptr())) }
        && exact.0 as usize != 0
    {
        return Some(exact);
    }

    struct Ctx<'a> {
        needle_low: String,
        found: Option<HWND>,
        _title: &'a str,
    }
    unsafe extern "system" fn cb(hwnd: HWND, lparam: LPARAM) -> BOOL {
        // SAFETY: `lparam` carries a pointer to `ctx`, which outlives the
        // synchronous enumeration; window text calls are plain Win32 queries.
        unsafe {
            let ctx = &mut *(lparam.0 as *mut Ctx<'_>);
            let length = GetWindowTextLengthW(hwnd);
            if length > 0 {
                let mut buffer = vec![0_u16; length as usize + 1];
                let _ = GetWindowTextW(hwnd, &mut buffer);
                if String::from_utf16_lossy(&buffer)
                    .to_lowercase()
                    .contains(&ctx.needle_low)
                {
                    ctx.found = Some(hwnd);
                    return FALSE;
                }
            }
            TRUE
        }
    }
    let mut ctx = Ctx {
        needle_low: title.to_lowercase(),
        found: None,
        _title: title,
    };
    // SAFETY: `ctx` outlives the synchronous enumeration callback.
    unsafe {
        let _ = EnumWindows(Some(cb), LPARAM(&mut ctx as *mut Ctx<'_> as isize));
    }
    ctx.found
}

fn activate(hwnd: HWND) {
    // SAFETY: plain window state queries and focus request.
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetForegroundWindow(hwnd);
        if GetForegroundWindow() == hwnd {
            return;
        }
        // Windows' foreground lock can refuse a request from a background
        // thread. Attaching to the foreground thread's input queue lets the
        // request through, the same trick the standalone helper uses.
        let fg = GetForegroundWindow();
        let current_tid = windows::Win32::System::Threading::GetCurrentThreadId();
        let fg_tid = GetWindowThreadProcessId(fg, None);
        if fg_tid != 0 && fg_tid != current_tid {
            use windows::Win32::System::Threading::AttachThreadInput;
            use windows::Win32::UI::WindowsAndMessaging::BringWindowToTop;
            let _ = AttachThreadInput(current_tid, fg_tid, true);
            let _ = BringWindowToTop(hwnd);
            let _ = SetForegroundWindow(hwnd);
            let _ = AttachThreadInput(current_tid, fg_tid, false);
        }
    }
}
