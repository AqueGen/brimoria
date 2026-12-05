use std::ptr::null_mut;
use std::sync::{Mutex, mpsc};
use std::thread;

use tauri::AppHandle;
use windows_sys::Win32::Foundation::ERROR_HOTKEY_ALREADY_REGISTERED;
use windows_sys::Win32::System::Threading::GetCurrentThreadId;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
    MOD_ALT, MOD_CONTROL, MOD_NOREPEAT, MOD_SHIFT, RegisterHotKey, UnregisterHotKey, VK_F1,
};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    GetMessageW, MSG, PM_NOREMOVE, PeekMessageW, PostThreadMessageW, WM_APP, WM_HOTKEY, WM_QUIT,
};

use crate::general_settings::Status;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Binding(u32, u32);

fn parse(input: &str) -> Result<Option<Binding>, Status> {
    if input.is_empty() {
        return Ok(None);
    }
    let (modifiers, key) = input.rsplit_once('+').ok_or(Status::InvalidValue)?;
    let mut mods = 0;
    for name in modifiers.split('+') {
        let bit = match name.to_ascii_lowercase().as_str() {
            "ctrl" | "control" => MOD_CONTROL,
            "alt" => MOD_ALT,
            "shift" => MOD_SHIFT,
            _ => return Err(Status::InvalidValue),
        };
        if mods & bit != 0 {
            return Err(Status::InvalidValue);
        }
        mods |= bit;
    }
    let key = key.to_ascii_uppercase();
    let code = match key.as_bytes() {
        [one] if one.is_ascii_alphanumeric() => u32::from(*one),
        _ => {
            let function = key
                .strip_prefix('F')
                .and_then(|n| n.parse::<u32>().ok())
                .filter(|n| (1..=24).contains(n) && *n != 12)
                .ok_or(Status::InvalidValue)?;
            u32::from(VK_F1) + function - 1
        }
    };
    Ok(Some(Binding(mods | MOD_NOREPEAT, code)))
}

type Registration = Option<(i32, Binding)>;
type Request = Box<dyn FnOnce(&mut Registration) + Send>;

struct Pending {
    next: Registration,
    unchanged: bool,
}

impl Pending {
    fn prepare(
        active: Registration,
        requested: Option<Binding>,
        register: impl FnOnce(i32, Binding) -> Result<(), Status>,
    ) -> Result<Self, Status> {
        let unchanged = active.map(|(_, binding)| binding) == requested;
        let next = if unchanged {
            active
        } else if let Some(binding) = requested {
            let id = if active.is_some_and(|(id, _)| id == 1) {
                2
            } else {
                1
            };
            register(id, binding)?;
            Some((id, binding))
        } else {
            None
        };
        Ok(Self { next, unchanged })
    }

    fn finish(self, active: &mut Registration, committed: bool, remove: impl FnOnce(Registration)) {
        if self.unchanged {
            return;
        }
        if committed {
            remove(*active);
            *active = self.next;
        } else {
            remove(self.next);
        }
    }
}

fn register(id: i32, binding: Binding) -> Result<(), Status> {
    if unsafe { RegisterHotKey(null_mut(), id, binding.0, binding.1) } != 0 {
        return Ok(());
    }
    let error = std::io::Error::last_os_error();
    Err(
        if error.raw_os_error() == Some(ERROR_HOTKEY_ALREADY_REGISTERED as i32) {
            Status::ShortcutConflict
        } else {
            Status::ShortcutUnavailable
        },
    )
}

fn unregister(entry: Registration) {
    if let Some((id, _)) = entry {
        unsafe { UnregisterHotKey(null_mut(), id) };
    }
}

pub(crate) struct Shortcut {
    thread: u32,
    requests: mpsc::Sender<Request>,
    worker: Mutex<Option<thread::JoinHandle<()>>>,
}

impl Shortcut {
    pub fn start(app: AppHandle) -> Result<Self, Status> {
        Self::start_with(move || {
            let handle = app.clone();
            let _ = app.run_on_main_thread(move || crate::tray::show_popup(&handle));
        })
    }

    fn start_with(pressed: impl Fn() + Send + 'static) -> Result<Self, Status> {
        let (requests, receiver) = mpsc::channel::<Request>();
        let (started, id) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("brimoria-shortcut".into())
            .spawn(move || {
                let mut message = MSG::default();
                unsafe { PeekMessageW(&mut message, null_mut(), 0, 0, PM_NOREMOVE) };
                if started.send(unsafe { GetCurrentThreadId() }).is_err() {
                    return;
                }
                let mut active: Registration = None;
                while unsafe { GetMessageW(&mut message, null_mut(), 0, 0) } > 0 {
                    match message.message {
                        WM_APP => {
                            while let Ok(request) = receiver.try_recv() {
                                request(&mut active);
                            }
                        }
                        WM_HOTKEY
                            if active.is_some_and(|(id, _)| message.wParam == id as usize) =>
                        {
                            pressed()
                        }
                        _ => {}
                    }
                }
                unregister(active);
            })
            .map_err(|_| Status::ShortcutUnavailable)?;
        Ok(Self {
            thread: id.recv().map_err(|_| Status::ShortcutUnavailable)?,
            requests,
            worker: Mutex::new(Some(worker)),
        })
    }

    pub fn change(
        &self,
        input: &str,
        persist: impl FnOnce() -> Result<(), Status>,
    ) -> Result<(), Status> {
        self.change_binding(parse(input)?, persist)
    }

    fn change_binding(
        &self,
        requested: Option<Binding>,
        persist: impl FnOnce() -> Result<(), Status>,
    ) -> Result<(), Status> {
        let worker = self.worker.lock().unwrap();
        if worker.is_none() {
            return Err(Status::ShortcutUnavailable);
        }
        let (prepared, ready) = mpsc::sync_channel(0);
        let (commit, decision) = mpsc::sync_channel(0);
        let (finished, done) = mpsc::sync_channel(0);
        self.requests
            .send(Box::new(move |active| {
                let pending = match Pending::prepare(*active, requested, register) {
                    Ok(pending) => pending,
                    Err(status) => {
                        let _ = prepared.send(Err(status));
                        return;
                    }
                };
                let committed = prepared.send(Ok(())).is_ok() && decision.recv().unwrap_or(false);
                pending.finish(active, committed, unregister);
                let _ = finished.send(());
            }))
            .map_err(|_| Status::ShortcutUnavailable)?;
        if unsafe { PostThreadMessageW(self.thread, WM_APP, 0, 0) } == 0 {
            return Err(Status::ShortcutUnavailable);
        }
        ready.recv().map_err(|_| Status::ShortcutUnavailable)??;
        let result = persist();
        commit
            .send(result.is_ok())
            .map_err(|_| Status::ShortcutUnavailable)?;
        done.recv().map_err(|_| Status::ShortcutUnavailable)?;
        result
    }

    pub fn close(&self) {
        if let Some(worker) = self.worker.lock().unwrap().take() {
            unsafe { PostThreadMessageW(self.thread, WM_QUIT, 0, 0) };
            let _ = worker.join();
        }
    }
}

impl Drop for Shortcut {
    fn drop(&mut self) {
        self.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shortcut_has_one_key_modifiers_and_native_no_repeat() {
        assert_eq!(
            parse("Ctrl+Alt+B"),
            Ok(Some(Binding(
                MOD_CONTROL | MOD_ALT | MOD_NOREPEAT,
                u32::from(b'B')
            )))
        );
        assert_eq!(parse(""), Ok(None));
        for invalid in [
            "A",
            "Alt+Alt+B",
            "Alt+B+C",
            "Ctrl+F12",
            "Ctrl+F25",
            "Shift+Nothing",
        ] {
            assert_eq!(parse(invalid), Err(Status::InvalidValue));
        }
    }

    #[test]
    fn conflict_save_failure_replacement_and_disable_keep_the_correct_registration() {
        let mut active = None;
        let default = parse("Ctrl+Alt+B").unwrap();
        let replacement = parse("Ctrl+Alt+F9").unwrap();
        Pending::prepare(active, default, |id, _| {
            assert_eq!(id, 1);
            Ok(())
        })
        .unwrap()
        .finish(&mut active, true, |prior| assert!(prior.is_none()));
        assert!(matches!(
            Pending::prepare(active, replacement, |_, _| Err(Status::ShortcutConflict)),
            Err(Status::ShortcutConflict)
        ));
        Pending::prepare(active, replacement, |id, _| {
            assert_eq!(id, 2);
            Ok(())
        })
        .unwrap()
        .finish(&mut active, false, |removed| {
            assert_eq!(removed.unwrap().0, 2)
        });
        assert_eq!(active, default.map(|binding| (1, binding)));
        Pending::prepare(active, replacement, |_, _| Ok(()))
            .unwrap()
            .finish(&mut active, true, |removed| {
                assert_eq!(removed.unwrap().0, 1)
            });
        Pending::prepare(active, None, |_, _| {
            panic!("disable must not register a new binding")
        })
        .unwrap()
        .finish(&mut active, true, |removed| {
            assert_eq!(removed.unwrap().0, 2)
        });
        assert_eq!(active, None);
    }
}
