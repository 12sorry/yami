// Безопасные обёртки над системными вызовами Linux/POSIX (flock, kill, SO_PEERCRED, poll,
// eventfd, inotify, prctl, access, statvfs, getifaddrs) с RAII-владением дескрипторами и памятью.
// Все `unsafe`-вызовы собраны здесь, чтобы остальная кодовая база оставалась безопасной.

use std::ffi::{CStr, CString};
use std::fs::File;
use std::net::Ipv4Addr;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::io::{AsRawFd, FromRawFd, OwnedFd, RawFd};
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::Path;
use std::process::Command;

/// UID текущего процесса (getuid всегда успешен).
pub fn uid() -> u32 {
    // SAFETY: getuid не имеет побочных эффектов и не ошибается
    unsafe { libc::getuid() }
}

/// Неблокирующая эксклюзивная блокировка файла (flock). Снимается автоматически при закрытии `f`.
pub fn try_lock_exclusive(f: &File) -> bool {
    // SAFETY: fd принадлежит живому открытому файлу `f`
    unsafe { libc::flock(f.as_raw_fd(), libc::LOCK_EX | libc::LOCK_NB) == 0 }
}

/// Послать сигнал конкретному процессу; `pid <= 0` отклоняется, чтобы не задеть группу процессов.
pub fn kill_pid(pid: i32, sig: i32) -> bool {
    if pid <= 0 {
        return false;
    }
    // SAFETY: pid > 0 проверен выше
    unsafe { libc::kill(pid as libc::pid_t, sig) == 0 }
}

/// Послать сигнал группе процессов `-pgid`; `pgid <= 0` отклоняется.
pub fn kill_pgid(pgid: i32, sig: i32) -> bool {
    if pgid <= 0 {
        return false;
    }
    // SAFETY: pgid > 0 проверен выше, отрицание адресует конкретную группу процессов
    unsafe { libc::kill(-(pgid as libc::pid_t), sig) == 0 }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PeerCred {
    pub pid: i32,
    pub uid: u32,
    pub gid: u32,
}

/// Учётные данные процесса на другом конце Unix-сокета (`SO_PEERCRED`).
pub fn peer_cred(s: &UnixStream) -> Option<PeerCred> {
    let mut cred = libc::ucred { pid: 0, uid: u32::MAX, gid: 0 };
    let expected = std::mem::size_of::<libc::ucred>() as libc::socklen_t;
    let mut len = expected;
    // SAFETY: getsockopt пишет не более `len` байт в валидный `cred`
    let r = unsafe {
        libc::getsockopt(
            s.as_raw_fd(),
            libc::SOL_SOCKET,
            libc::SO_PEERCRED,
            (&mut cred as *mut libc::ucred).cast(),
            &mut len,
        )
    };
    if r == 0 && len == expected {
        Some(PeerCred { pid: cred.pid, uid: cred.uid, gid: cred.gid })
    } else {
        None
    }
}

/// Подождать готовности одного дескриптора к чтению (`POLLIN`) не дольше `timeout_ms`.
pub fn poll_readable(fd: RawFd, timeout_ms: i32) -> bool {
    if fd < 0 {
        return false;
    }
    let mut p = libc::pollfd { fd, events: libc::POLLIN, revents: 0 };
    // SAFETY: `p` — один валидный pollfd на стеке
    unsafe { libc::poll(&mut p, 1, timeout_ms) > 0 && (p.revents & libc::POLLIN) != 0 }
}

/// Подождать событий на `a` и необязательном `b` с маской `POLLIN`.
/// Возвращает `(revents_a, revents_b)` либо `(0, 0)` при таймауте/ошибке.
pub fn poll_two(a: RawFd, b: Option<RawFd>, timeout_ms: i32) -> (i16, i16) {
    let mut pfds = [
        libc::pollfd { fd: a, events: libc::POLLIN, revents: 0 },
        libc::pollfd { fd: b.unwrap_or(-1), events: libc::POLLIN, revents: 0 },
    ];
    let nfds = if b.is_some_and(|fd| fd >= 0) { 2 } else { 1 };
    // SAFETY: `pfds` содержит как минимум `nfds` валидных записей на стеке
    let r = unsafe { libc::poll(pfds.as_mut_ptr(), nfds, timeout_ms) };
    if r > 0 {
        (pfds[0].revents, if nfds == 2 { pfds[1].revents } else { 0 })
    } else {
        (0, 0)
    }
}

/// Неблокирующий `eventfd` для пробуждения `poll` между потоками.
pub struct EventFd(OwnedFd);

impl EventFd {
    pub fn new() -> Option<Self> {
        // SAFETY: обычный eventfd с CLOEXEC и NONBLOCK, владение сразу передаётся в OwnedFd
        let fd = unsafe { libc::eventfd(0, libc::EFD_CLOEXEC | libc::EFD_NONBLOCK) };
        if fd < 0 {
            return None;
        }
        // SAFETY: fd >= 0, только что создан и никому не передан
        Some(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn notify(&self) {
        let one: u64 = 1;
        // SAFETY: fd валиден на время жизни `self`, буфер ровно 8 байт
        let _ = unsafe { libc::write(self.0.as_raw_fd(), (&one as *const u64).cast(), 8) };
    }

    pub fn drain(&self) {
        let mut v: u64 = 0;
        // SAFETY: fd валиден и неблокирующий, буфер ровно 8 байт
        let _ = unsafe { libc::read(self.0.as_raw_fd(), (&mut v as *mut u64).cast(), 8) };
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// Неблокирующий экземпляр `inotify` с автоматическим закрытием дескриптора.
pub struct Inotify(OwnedFd);

impl Inotify {
    pub fn new() -> Option<Self> {
        // SAFETY: обычный inotify_init1 с CLOEXEC и NONBLOCK, владение сразу передаётся в OwnedFd
        let fd = unsafe { libc::inotify_init1(libc::IN_CLOEXEC | libc::IN_NONBLOCK) };
        if fd < 0 {
            return None;
        }
        // SAFETY: fd >= 0, только что создан и никому не передан
        Some(Self(unsafe { OwnedFd::from_raw_fd(fd) }))
    }

    pub fn add_watch(&self, path: &Path, mask: u32) -> bool {
        let Ok(c) = CString::new(path.as_os_str().as_encoded_bytes()) else { return false };
        // SAFETY: fd валиден, `c` — нуль-терминированная строка на время вызова
        unsafe { libc::inotify_add_watch(self.0.as_raw_fd(), c.as_ptr(), mask) >= 0 }
    }

    pub fn drain(&self) {
        let mut buf = [0u8; 4096];
        // SAFETY: fd валиден и открыт с IN_NONBLOCK; буфер валиден на длину `buf.len()`
        while unsafe { libc::read(self.0.as_raw_fd(), buf.as_mut_ptr().cast(), buf.len()) } > 0 {}
    }

    pub fn as_raw_fd(&self) -> RawFd {
        self.0.as_raw_fd()
    }
}

/// Назначить дочернему процессу сигнал `sig` при завершении родителя (`PR_SET_PDEATHSIG`).
pub fn set_pdeathsig(cmd: &mut Command, sig: i32) {
    // SAFETY: prctl безопасен в pre_exec (async-signal-safe)
    unsafe {
        cmd.pre_exec(move || {
            libc::prctl(libc::PR_SET_PDEATHSIG, sig);
            Ok(())
        });
    }
}

/// Проверка прав записи (`access(path, W_OK)`).
pub fn access_writable(path: &Path) -> bool {
    let Ok(c) = CString::new(path.as_os_str().as_bytes()) else { return false };
    // SAFETY: `c` — нуль-терминированная строка на время вызова
    unsafe { libc::access(c.as_ptr(), libc::W_OK) == 0 }
}

/// Общий и доступный объём файловой системы в байтах (`statvfs`).
pub fn statvfs_bytes(path: &Path) -> Option<(f64, f64)> {
    let c = CString::new(path.as_os_str().as_bytes()).ok()?;
    // SAFETY: `statvfs` — POD-структура без инвариантов, целиком заполняется ядром
    let mut st: libc::statvfs = unsafe { std::mem::zeroed() };
    // SAFETY: `c` и `st` валидны на время вызова
    if unsafe { libc::statvfs(c.as_ptr(), &mut st) } != 0 {
        return None;
    }
    let total = st.f_blocks as f64 * st.f_frsize as f64;
    let free = st.f_bavail as f64 * st.f_frsize as f64;
    Some((total, free))
}

struct IfAddrs(*mut libc::ifaddrs);

impl Drop for IfAddrs {
    fn drop(&mut self) {
        if !self.0.is_null() {
            // SAFETY: указатель получен от успешного `getifaddrs` и освобождается ровно один раз
            unsafe { libc::freeifaddrs(self.0) };
        }
    }
}

/// Первый IPv4-адрес сетевого интерфейса `iface` (или пустая строка).
pub fn ipv4_for_iface(iface: &str) -> String {
    let mut raw: *mut libc::ifaddrs = std::ptr::null_mut();
    // SAFETY: `getifaddrs` заполняет `raw` связным списком или возвращает != 0
    if unsafe { libc::getifaddrs(&mut raw) } != 0 {
        return String::new();
    }
    let list = IfAddrs(raw);
    let mut p = list.0;
    while !p.is_null() {
        // SAFETY: `p` не null и указывает на элемент списка, принадлежащего `list`
        let a = unsafe { &*p };
        p = a.ifa_next;
        if a.ifa_addr.is_null() || a.ifa_name.is_null() {
            continue;
        }
        // SAFETY: `ifa_addr` проверен на null
        if unsafe { (*a.ifa_addr).sa_family } as i32 != libc::AF_INET {
            continue;
        }
        // SAFETY: `ifa_name` проверен на null и является C-строкой внутри `list`
        let name = unsafe { CStr::from_ptr(a.ifa_name) };
        if name.to_bytes() == iface.as_bytes() {
            // SAFETY: `sa_family == AF_INET`, поэтому `ifa_addr` указывает на `sockaddr_in`
            let sin = unsafe { &*(a.ifa_addr as *const libc::sockaddr_in) };
            return Ipv4Addr::from(u32::from_be(sin.sin_addr.s_addr)).to_string();
        }
    }
    String::new()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs::{self, OpenOptions};

    #[test]
    fn uid_and_kill_guards() {
        let _ = uid();
        assert!(!kill_pid(0, libc::SIGTERM));
        assert!(!kill_pid(-1, libc::SIGTERM));
        assert!(!kill_pgid(0, libc::SIGTERM));
        assert!(!kill_pgid(-5, libc::SIGTERM));
    }

    #[test]
    fn flock_detects_contention() {
        let p = std::env::temp_dir().join(format!("yami-os-lock-{}", std::process::id()));
        let f1 = OpenOptions::new().create(true).truncate(true).read(true).write(true).open(&p).unwrap();
        let f2 = OpenOptions::new().read(true).write(true).open(&p).unwrap();
        assert!(try_lock_exclusive(&f1));
        assert!(!try_lock_exclusive(&f2));
        drop(f1);
        assert!(try_lock_exclusive(&f2));
        drop(f2);
        let _ = fs::remove_file(p);
    }

    #[test]
    fn peer_cred_matches_self() {
        let (a, _b) = UnixStream::pair().unwrap();
        let cred = peer_cred(&a).expect("peer cred");
        assert_eq!(cred.uid, uid());
        assert!(cred.pid > 0);
    }

    #[test]
    fn eventfd_and_poll_two_work() {
        let efd = EventFd::new().expect("eventfd");
        assert_eq!(poll_two(efd.as_raw_fd(), None, 0), (0, 0));
        efd.notify();
        let (ra, _) = poll_two(efd.as_raw_fd(), None, 100);
        assert_ne!(ra & libc::POLLIN, 0);
        efd.drain();
        assert_eq!(poll_two(efd.as_raw_fd(), None, 0), (0, 0));
    }

    #[test]
    fn inotify_detects_open_close() {
        let p = std::env::temp_dir().join(format!("yami-os-ino-{}", std::process::id()));
        fs::write(&p, b"hi").unwrap();
        let ino = Inotify::new().expect("inotify");
        assert!(ino.add_watch(&p, libc::IN_OPEN | libc::IN_CLOSE_NOWRITE));
        let _ = fs::read(&p);
        assert!(poll_readable(ino.as_raw_fd(), 200));
        ino.drain();
        let _ = fs::remove_file(p);
    }

    #[test]
    fn statvfs_and_loopback_ipv4() {
        let (total, _free) = statvfs_bytes(Path::new("/")).expect("statvfs /");
        assert!(total > 0.0);
        assert_eq!(ipv4_for_iface("lo"), "127.0.0.1");
    }
}
