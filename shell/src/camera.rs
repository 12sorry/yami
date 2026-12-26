// Кто держит камеру, для индикатора приватности (privacy.rs): inotify на /dev/video* будит нить при
// каждом открытии и закрытии (опроса нет), тогда она смотрит, чьи процессы держат эти файлы. Камеру,
// подключённую позже, нить замечает, пересматривая /dev раз в 30 с. Нить живёт, только пока индикатор
// камеры в баре: убрали — она выходит при следующем пробуждении. Идея из форка yami-lite.

use crate::app::Msg;
use calloop::channel::Sender;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;
use yami_px::os::{poll_two, EventFd, Inotify};

static WANT: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static WAKE: OnceLock<Option<EventFd>> = OnceLock::new();

fn wake_fd() -> Option<&'static EventFd> {
    WAKE.get_or_init(EventFd::new).as_ref()
}

fn wake_watch() {
    if let Some(efd) = WAKE.get().and_then(|o| o.as_ref()) {
        efd.notify();
    }
}

fn devices() -> Vec<String> {
    let mut v: Vec<String> = std::fs::read_dir("/dev").into_iter().flatten().flatten().map(|e| e.path().to_string_lossy().into_owned()).filter(|p| p.starts_with("/dev/video")).collect();
    v.sort();
    v
}

/// имена процессов, у которых открыта камера (чужие /proc не покажет — видны только свои программы).
/// Камера через PipeWire (портал Camera) открыта самим pipewire: тогда имя — «pipewire»
fn users() -> Vec<String> {
    let mut out: Vec<String> = vec![];
    for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
        let Some(pid) = e.file_name().to_str().and_then(|s| s.parse::<u32>().ok()) else { continue };
        let Ok(fds) = std::fs::read_dir(format!("/proc/{pid}/fd")) else { continue };
        if fds.flatten().any(|f| std::fs::read_link(f.path()).is_ok_and(|t| t.as_os_str().as_encoded_bytes().starts_with(b"/dev/video"))) {
            let comm = std::fs::read_to_string(format!("/proc/{pid}/comm")).unwrap_or_default().trim().to_string();
            if !comm.is_empty() && !out.contains(&comm) {
                out.push(comm);
            }
        }
    }
    out
}

/// индикатор камеры в баре (или нет); нить запускается по первому требованию
pub fn want(on: bool, tx: &Sender<Msg>) {
    WANT.store(on, Ordering::SeqCst);
    wake_watch();
    if !on || RUNNING.swap(true, Ordering::SeqCst) {
        return;
    }
    let tx = tx.clone();
    let ok = std::thread::Builder::new().name("camera".into()).spawn(move || {
        // want(true) между выходом из watch и снятием RUNNING вернулся бы ни с чем: нить забирает его сама.
        // Огонёк гаснет, пока RUNNING ещё у этой нити: новая не успеет прислать своё раньше этого
        while watch(&tx) {
            let _ = tx.send(Msg::Camera(vec![]));
            RUNNING.store(false, Ordering::SeqCst);
            if !WANT.load(Ordering::SeqCst) || RUNNING.swap(true, Ordering::SeqCst) {
                return;
            }
        }
        RUNNING.store(false, Ordering::SeqCst);
    });
    if ok.is_err() {
        RUNNING.store(false, Ordering::SeqCst);
    }
}

/// true — вышла, потому что больше не нужна; false — inotify нет или шелл уходит
fn watch(tx: &Sender<Msg>) -> bool {
    let Some(mut ino) = Inotify::new() else { return false };
    let wake = wake_fd();
    let mut watched: Vec<String> = vec![];
    let mut last: Option<Vec<String>> = None;
    while WANT.load(Ordering::Relaxed) {
        let now = devices();
        if now != watched {
            for d in &now {
                ino.add_watch(Path::new(d), libc::IN_OPEN | libc::IN_CLOSE_WRITE | libc::IN_CLOSE_NOWRITE);
            }
            watched = now;
        }
        let u = if watched.is_empty() { vec![] } else { users() };
        if last.as_ref() != Some(&u) {
            if tx.send(Msg::Camera(u.clone())).is_err() {
                return false;
            }
            last = Some(u);
        }
        // ждать события камеры не дольше 30 с (или мгновенно проснуться по eventfd при смене WANT)
        let (ra, rb) = poll_two(ino.as_raw_fd(), wake.map(EventFd::as_raw_fd), 30_000);
        if (rb & libc::POLLIN) != 0 {
            if let Some(efd) = wake {
                efd.drain();
            }
        }
        if (ra & (libc::POLLERR | libc::POLLNVAL | libc::POLLHUP)) != 0 {
            // сломанный дескриптор: пересоздать inotify вместо 100% CPU цикла
            let Some(next) = Inotify::new() else { return false };
            ino = next;
            watched.clear();
            std::thread::sleep(std::time::Duration::from_millis(250));
            continue;
        }
        if (ra & libc::POLLIN) != 0 {
            ino.drain();
            // открытие и закрытие идут пачкой: дать программе договорить
            std::thread::sleep(std::time::Duration::from_millis(150));
            ino.drain();
        }
    }
    true
}
