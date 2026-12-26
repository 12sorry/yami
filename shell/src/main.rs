// YAMI // шелл для Wayland на Rust (niri, Hyprland, sway, wlroots): бар, лаунчер, буфер, питание, настройки, уведомления,
// трей, всплывашки (календарь, звук, сеть, bluetooth, система), виджеты рабочего стола,
// заголовки окон в режиме «стол», блокировка. Рисует сам, пикселями, в shm — без тулкитов.
//
//   yami-shell                запустить (так зовёт niri)
//   yami <команда>            то же, что yami-shell <команда>: справка — `yami help` (cli/cmd.rs)

pub use yami_px::time as clock;
pub use yami_px::{font, gfx, icons, theme};

// Ядро шелла
mod app;
mod calc;
mod click;
mod config;
mod dirs;
mod i18n;
mod input;
mod ipc;
mod lite;
mod msgs;
mod prefs;
mod render;
mod tick;
mod ui;
mod wayland;

// Подсистемы по областям
mod cli;
mod compositor;
mod panels;
mod recolor;
mod services;
mod settings;
mod wizard;

// Реэкспорты подмодулей в корень крейта для совместимости существующих путей `crate::<mod>`
pub(crate) use cli::{clean, cmd, doctor, need, report, shot, update, upinstall};
pub(crate) use compositor::{comp, compcfg, hypr, hyprcfg, hyprkeys, niri, niricfg, sway, wlr};
pub(crate) use panels::{bar, control, curtain, dock, launcher, lock, menu, notif, popups, power, reply, titles, wall, walls, widgets};
pub(crate) use recolor::{bundle, catalog, recolor_apps, recolor_art, recolor_data, recolor_math, recolor_tpl, restyle};
pub(crate) use services::{agents, audio, bright, camera, dbus, ddc, gameboost, games, login, lyrics, media, net, night, pam, phone, plugins, privacy, proc, profile, session, skwd, sleep, sys, weather, workspaces};
pub(crate) use settings::{animtab, backups, bartab, bttab, displays, fonttab, iconsets, keys, nettab, phonetab, screenmap, settabs, shotcfg, soundtab, themetab, updtab};
pub(crate) use wizard::{welcome, wizinst, wizpages};

fn main() {
    // sudo спрашивает пароль для установки модулей из первой настройки (wizard/wizinst.rs)
    if wizinst::askpass() {
        return;
    }
    // большие буферы (обои, скриншоты, обложки) — сразу через mmap и обратно системе при
    // освобождении: иначе glibc поднимает порог и держит их в куче нитей после каждого декода
    // (musl так не делает, и настроек этих у него нет)
    #[cfg(target_env = "gnu")]
    unsafe {
        libc::mallopt(libc::M_MMAP_THRESHOLD, 256 << 10);
        libc::mallopt(libc::M_ARENA_MAX, 2);
    }
    let args: Vec<String> = std::env::args().collect();
    // `yami` (ссылка на этот бинарь) без команды — справка; `yami-shell` без команды — шелл
    let me = args.first().map(|a| a.rsplit('/').next().unwrap_or(a).to_string()).unwrap_or_default();
    if args.len() == 1 && me != "yami" {
        app::run();
        return;
    }
    std::process::exit(cmd::run(&args[1..], &me))
}
