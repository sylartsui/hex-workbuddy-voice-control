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
use windows::Win32::System::Variant::{VARIANT, VARIANT_0, VARIANT_0_0, VARIANT_0_0_0, VT_I4};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, IUIAutomation, IUIAutomationCondition, IUIAutomationElement,
    IUIAutomationElementArray, TreeScope_Descendants, UIA_ControlTypePropertyId,
    UIA_EditControlTypeId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    EnumWindows, FindWindowW, GetForegroundWindow, GetWindowTextLengthW, GetWindowTextW,
    GetWindowThreadProcessId, IsIconic, SW_RESTORE, SetForegroundWindow, ShowWindow,
};
use windows::core::BOOL;

/// Default window title substring used to find WorkBuddy. Overridable through
/// the `labs.workbuddy_window_title` settings key.
pub(crate) const DEFAULT_WINDOW_TITLE: &str = "WorkBuddy";

/// Spawns the focus work on its own thread so a slow UIA walk never stalls the
/// dictation loop. The short delay is covered by the person starting to speak
/// before they release the shortcut.
pub(crate) fn focus_async(window_title: String) {
    thread::spawn(move || {
        let _ = focus(&window_title);
    });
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

    // COM is initialized on this thread; plain UIA COM calls.
    unsafe {
        let automation: IUIAutomation =
            CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).ok()?;
        let edit_type = VARIANT {
            Anonymous: VARIANT_0 {
                Anonymous: std::mem::ManuallyDrop::new(VARIANT_0_0 {
                    vt: VT_I4,
                    wReserved1: 0,
                    wReserved2: 0,
                    wReserved3: 0,
                    Anonymous: VARIANT_0_0_0 {
                        lVal: UIA_EditControlTypeId.0,
                    },
                }),
            },
        };
        let condition: IUIAutomationCondition = automation
            .CreatePropertyCondition(UIA_ControlTypePropertyId, &edit_type)
            .ok()?;

        // Wake the tree a few times: the first walks of an Electron app can
        // return no edits until accessibility is live. Keep the widest,
        // lowest edit in the left (chat) half of the window.
        let mut best: Option<(IUIAutomationElement, i32)> = None;
        for _ in 0..4 {
            let root = automation.ElementFromHandle(hwnd).ok()?;
            let edits: IUIAutomationElementArray =
                root.FindAll(TreeScope_Descendants, &condition).ok()?;
            let count = edits.Length().ok()?;
            for index in 0..count {
                let Ok(element) = edits.GetElement(index) else {
                    continue;
                };
                let Ok(RECT {
                    left,
                    top,
                    right,
                    bottom,
                }) = element.CurrentBoundingRectangle()
                else {
                    continue;
                };
                let width = right - left;
                let height = bottom - top;
                // The chat composer: a wide, reasonably tall Edit in the left
                // portion, excluding the right-hand code editor.
                if width > 400
                    && height > 30
                    && left < 1100
                    && best.as_ref().is_none_or(|(_, best_top)| top > *best_top)
                {
                    best = Some((element, top));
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
