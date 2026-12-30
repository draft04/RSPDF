use crate::{APP, win::*};
use rspdf::engine::Cancellation;
use rspdf::update::{self, Error, StagedInstaller, VerifiedUpdate};
use std::cell::RefCell;
use std::sync::{
    Arc,
    atomic::{AtomicU64, Ordering},
    mpsc,
};
use std::time::{Duration, Instant};

const TIMER: usize = 515;
const INTERVAL: Duration = Duration::from_secs(6 * 3600);

enum Event {
    Check(Result<Option<VerifiedUpdate>, Error>),
    Download(Result<StagedInstaller, Error>),
}

#[derive(Default)]
struct UpdateState {
    due: Option<Instant>,
    task: Option<(Cancellation, mpsc::Receiver<Event>)>,
    progress: Arc<AtomicU64>,
    previous_progress: u64,
    update: Option<VerifiedUpdate>,
    staged: Option<StagedInstaller>,
    install: Option<StagedInstaller>,
    status: Option<Error>,
    checking: bool,
    automatic: bool,
    preference: Option<std::path::PathBuf>,
}

thread_local! { static STATE: RefCell<UpdateState> = RefCell::default(); }

#[link(name = "user32")]
unsafe extern "system" {
    fn SetTimer(window: H, timer: usize, interval: u32, callback: H) -> usize;
}

pub fn start(window: H) {
    if update::channel() == update::Channel::Standalone {
        let _ = std::thread::Builder::new()
            .name("rspdf-update-cleanup".into())
            .spawn(update::recover_staging);
    }
    if !update::enabled() {
        return;
    }
    let preference = APP.with_borrow(|a| {
        a.preferences_path
            .as_ref()
            .map(|p| p.with_file_name("updates.conf"))
    });
    use std::io::Read;
    let automatic = preference
        .as_ref()
        .and_then(|p| {
            let mut bytes = Vec::new();
            std::fs::File::open(p)
                .ok()?
                .take(8)
                .read_to_end(&mut bytes)
                .ok()?;
            Some(bytes != b"off\n")
        })
        .unwrap_or(true);
    STATE.with_borrow_mut(|s| {
        s.automatic = automatic;
        s.preference = preference;
    });
    // SAFETY: the reader owns this window timer until the HWND is destroyed.
    unsafe {
        SetTimer(window, TIMER, 250, 0);
    }
    if automatic {
        check();
    }
}

fn run(s: &mut UpdateState, task: impl FnOnce(Cancellation) -> Event + Send + 'static) {
    let (tx, rx) = mpsc::channel();
    let cancel = Cancellation::default();
    let worker_cancel = cancel.clone();
    match std::thread::Builder::new()
        .name("rspdf-update".into())
        .spawn(move || {
            let _ = tx.send(task(worker_cancel));
        }) {
        Ok(_) => s.task = Some((cancel, rx)),
        Err(_) => s.status = Some(Error::Storage),
    }
}

pub fn check() {
    if !update::enabled() {
        return;
    }
    STATE.with_borrow_mut(|s| {
        if s.task.is_some() || s.staged.is_some() || s.install.is_some() {
            return;
        }
        s.checking = true;
        s.update = None;
        s.status = None;
        s.due = Some(Instant::now() + INTERVAL);
        run(s, |cancel| Event::Check(update::check(&cancel)));
    });
}

pub fn timer(id: usize) -> bool {
    if id != TIMER {
        return false;
    }
    let (changed, due) = STATE.with_borrow_mut(|s| {
        let mut changed = false;
        let event = s.task.as_ref().and_then(|(_, rx)| match rx.try_recv() {
            Ok(event) => Some(event),
            Err(mpsc::TryRecvError::Disconnected) => Some(Event::Check(Err(Error::Storage))),
            Err(mpsc::TryRecvError::Empty) => None,
        });
        if let Some(event) = event {
            let cancelled = s
                .task
                .take()
                .is_some_and(|(cancel, _)| cancel.check().is_err());
            let event = if cancelled {
                Event::Check(Err(Error::Cancelled))
            } else {
                event
            };
            match event {
                Event::Check(Ok(update)) => s.update = update,
                Event::Download(Ok(staged)) => s.staged = Some(staged),
                Event::Check(Err(error)) | Event::Download(Err(error)) => s.status = Some(error),
            }
            changed = true;
        }
        let progress = s.progress.load(Ordering::Relaxed);
        if progress != s.previous_progress {
            s.previous_progress = progress;
            changed = true;
        }
        (
            changed,
            s.automatic
                && s.task.is_none()
                && s.staged.is_none()
                && s.install.is_none()
                && s.due.is_some_and(|due| Instant::now() >= due),
        )
    });
    if due {
        check();
    }
    if changed || due {
        crate::help_dialog::refresh_updates();
    }
    true
}

pub fn cancel() {
    STATE.with_borrow_mut(|s| {
        if let Some((cancel, _)) = &s.task {
            cancel.cancel();
        }
        s.staged = None;
    });
}

pub fn toggle_automatic() {
    STATE.with_borrow_mut(|s| {
        s.automatic = !s.automatic;
        if let Some(path) = &s.preference
            && crate::theme::write_preference(path, if s.automatic { b"on\n" } else { b"off\n" })
                .is_err()
        {
            s.automatic = !s.automatic;
            s.status = Some(Error::Storage);
        }
        if s.automatic && s.due.is_none() {
            s.due = Some(Instant::now() + INTERVAL);
        }
    });
    crate::help_dialog::refresh_updates();
}

pub fn action(owner: H) -> bool {
    let install = STATE.with_borrow_mut(|s| {
        if s.task.is_some() {
            return false;
        }
        if let Some(staged) = s.staged.take() {
            s.install = Some(staged);
            return true;
        }
        if let Some(update) = s.update.clone() {
            s.progress.store(0, Ordering::Relaxed);
            let progress = s.progress.clone();
            s.checking = false;
            s.status = None;
            run(s, move |cancel| {
                Event::Download(StagedInstaller::download(&update, &cancel, |bytes| {
                    progress.store(bytes, Ordering::Relaxed)
                }))
            });
        }
        false
    });
    if install {
        // SAFETY: this is the live reader HWND. WM_CLOSE processes dirty tabs.
        if unsafe { PostMessageW(owner, 0x10, 0, 0) } == 0 {
            abort_install();
            return false;
        }
    }
    install
}

pub fn installing() -> bool {
    STATE.with_borrow(|s| s.install.is_some())
}
pub fn abort_install() {
    STATE.with_borrow_mut(|s| s.install = None);
}

pub fn launch() -> bool {
    match STATE.with_borrow_mut(|s| s.install.take()) {
        Some(installer) => installer.launch().is_ok(),
        None => true,
    }
}

pub fn display(english: bool) -> (String, &'static str, bool, &'static str, bool) {
    let l = |es, en| if english { en } else { es };
    STATE.with_borrow(|s| {
        let message = if update::channel() == update::Channel::Packaged {
            l(
                "Microsoft Store gestiona las actualizaciones de esta instalación.",
                "Updates for this installation are managed by Microsoft Store.",
            )
            .into()
        } else if !update::enabled() {
            l(
                "Canal seguro sin configurar.",
                "Secure channel is not configured.",
            )
            .into()
        } else if let Some(error) = &s.status {
            match error {
                Error::Cancelled => l("Operaci\u{00f3}n cancelada.", "Operation cancelled."),
                Error::Network => l(
                    "No se pudo conectar con GitHub Releases.",
                    "Could not reach GitHub Releases.",
                ),
                Error::Storage => l(
                    "No se pudo preparar el instalador.",
                    "Could not prepare the installer.",
                ),
                _ => l(
                    "La verificaci\u{00f3}n de la actualizaci\u{00f3}n fall\u{00f3}.",
                    "Update verification failed.",
                ),
            }
            .into()
        } else if s.task.is_some() && s.checking {
            l("Buscando actualizaciones...", "Checking for updates...").into()
        } else if let Some(update) = &s.update {
            let status = if s.task.is_some() {
                let percent = s.previous_progress.saturating_mul(100) / update.size();
                format!("{} {percent} %", l("Descargando", "Downloading"))
            } else if s.staged.is_some() {
                l("Instalador verificado.", "Installer verified.").into()
            } else {
                l(
                    "Firma del manifiesto verificada.",
                    "Manifest signature verified.",
                )
                .into()
            };
            format!(
                "{} {}\n{}\n\n{}",
                l("Versi\u{00f3}n disponible:", "Available version:"),
                update.version(),
                status,
                update.notes()
            )
        } else {
            l(
                "No hay actualizaciones estables disponibles.",
                "No stable updates are available.",
            )
            .into()
        };
        let action = if s.staged.is_some() {
            l("Instalar", "Install")
        } else {
            l("Descargar", "Download")
        };
        let auto = if s.automatic {
            l("Autom\u{00e1}ticas: s\u{00ed}", "Automatic: on")
        } else {
            l("Autom\u{00e1}ticas: no", "Automatic: off")
        };
        (
            message,
            action,
            s.update.is_some() && s.task.is_none(),
            auto,
            s.task.is_some(),
        )
    })
}
