// Тик шелла: раз в секунду (100 мс, пока что-то движется) — часы, датчики, батарея, файл
// настроек, обновления; таймеры простоя (замок, гашение экрана).

use crate::app::*;
use crate::clock::local_now;
use crate::proc::reap_inherited;
use std::time::{Duration, Instant};

impl App {
    // ── тик: часы, датчики, файл настроек ───────────────────────────────────
    pub(crate) fn tick_interval(&self) -> Duration {
        let fast = !self.st.notifs.popups.is_empty() || self.st.osd.is_some() || self.st.field_focus.is_some() || self.st.lock.active || self.st.modal == Some(Modal::Launcher);
        let fast = fast || self.st.upd.busy.is_some() || self.st.dock.leave.is_some() || !self.st.dock.bounce.is_empty();
        let ms = if fast { 100 } else { 1000 };
        // текст песни с метками: следующий тик — к смене строки, а не через секунду
        let next = self.lyrics_live().then(|| self.st.media.lyrics.next_in(self.st.media.cur.now_pos())).flatten().map(|s| (s * 1000.0) as u64 + 20);
        Duration::from_millis(next.map_or(ms, |n| n.clamp(40, ms)))
    }

    /// всплывашка показывает текст песни с метками времени, и трек играет
    fn lyrics_live(&self) -> bool {
        self.st.media.lyrics.synced && self.st.media.cur.playing() && matches!(crate::popups::media_view(&self.st), "lyrics" | "both") && self.st.popup_is("media")
    }

    /// батарея садится: одно уведомление на 10% и одно на 5%, пока не поставят на зарядку
    pub(crate) fn bat_check(&mut self) {
        let Some(b) = self.st.sys.bat else { return };
        if b.charging || b.plugged {
            self.st.bat_warn = 0;
            return;
        }
        let lvl = if b.pct <= 5 { 2 } else if b.pct <= 10 { 1 } else { 0 };
        if lvl > self.st.bat_warn {
            self.st.bat_warn = lvl;
            let left = b.mins.map(|m| crate::tf!("осталось {} мин", "{} min left", "faltam {} min", m)).unwrap_or_default();
            self.toast_note(&crate::tf!("батарея {}%", "battery {}%", "bateria {}%", b.pct), if left.is_empty() { "подключи зарядку" } else { &left });
        }
    }

    pub(crate) fn tick(&mut self) {
        reap_inherited();
        let now = Instant::now();
        // старт позади (конфиги, темы значков, шрифты, все модули) или окно закрыто полминуты
        // назад: их код больше не исполняется — из памяти; нужное вернётся из кеша страниц
        if self.shed_at.is_some_and(|t| now >= t) && self.st.modal.is_none() && self.st.popup.is_none() {
            self.shed_at = None;
            yami_px::shed_code();
        }
        // текст песни: звучит следующая строка — перерисовать
        if self.lyrics_live() {
            let at = self.st.media.lyrics.now(self.st.media.cur.now_pos());
            if at != self.st.media.lyrics.shown {
                self.st.media.lyrics.shown = at;
                self.dirty(&SKind::Popup);
            }
        }
        // мигание курсора ввода — раз в полсекунды
        let blink = (self.st.started.elapsed().as_millis() / 500).is_multiple_of(2);
        if blink != self.st.blink {
            self.st.blink = blink;
            if self.st.field_focus.is_some() || self.st.lock.active || self.st.modal == Some(Modal::Launcher) {
                self.dirty(&SKind::Modal);
                self.dirty_where(|k| matches!(k, SKind::Widget(_) | SKind::Popup));
                for l in self.lock_surfs.iter_mut() {
                    if self.outputs.outputs().any(|o| o == l.wl) {
                        l.dirty = true;
                    }
                }
            }
        }
        if now.duration_since(self.last_sample) >= Duration::from_millis(990) {
            self.last_sample = now;
            // игра на весь экран закрывает все бары: датчики видеокарты не нужны, а nvidia-smi раз в
            // 3 с под игрой — лишняя работа драйвера (рывки кадров)
            let fo = self.focus_out();
            let hidden = self.st.game.fullscreen && self.output_names().iter().all(|n| *n == fo || !self.bar_on(n));
            let prev_bar = (self.st.sys.bat, self.st.sys.online, self.st.sys.wifi, self.st.sys.disk);
            let want = self.sys_want(hidden);
            self.st.sys.sample_with(want, false);
            self.weather_tick();
            self.wall_park();
            self.bat_check();
            // память видна только в настройках: не читать её каждую секунду зря
            if self.st.modal == Some(Modal::Settings) || self.st.rss == 0.0 {
                self.st.rss = crate::sys::self_mem_mb();
            }
            // вкладка скриншотов показывает файл yami-shot: он мог поменять его сам
            if self.st.modal == Some(Modal::Settings) && self.st.settings.shot_cfg.fresh() {
                self.dirty(&SKind::Modal);
            }
            // плеер во всплывашке: время и полоса позиции идут (с эквалайзером их двигают его кадры)
            if crate::popups::shows_player(&self.st) && self.st.media.cur.playing() && !crate::popups::shows_viz(&self.st) {
                self.dirty(&SKind::Popup);
            }
            let lt = local_now();
            let min_changed = lt.min != self.last_min;
            if min_changed {
                self.last_min = lt.min;
            }
            let bar_live = !hidden && ((self.st.set.clock_seconds && self.st.set.on_bar("clock")) || ["cpu", "ram", "temp", "gpu", "netspeed"].iter().any(|m| self.st.set.on_bar(m)));
            let bar_slow_changed = !hidden && ((self.st.set.on_bar("bat") && self.st.sys.bat != prev_bar.0) || (self.st.set.on_bar("net") && (self.st.sys.online != prev_bar.1 || self.st.sys.wifi != prev_bar.2)) || (self.st.set.on_bar("disk") && self.st.sys.disk != prev_bar.3));
            if min_changed || bar_live || bar_slow_changed {
                self.dirty(&SKind::Bar);
            }
            let widget_live = self.st.set.widgets.iter().any(|w| w.on && (w.kind == "clock" || w.kind == "graph" || w.kind == "net"));
            if min_changed || widget_live {
                self.dirty_where(|k| matches!(k, SKind::Widget(_)));
            }
            if min_changed || self.st.popup_is("sys") || self.st.popup_is("net") || (self.st.popup_is("profile") && self.st.sys.bat != prev_bar.0) {
                self.dirty(&SKind::Popup);
            }
            if min_changed || self.st.set.clock_seconds {
                for l in self.lock_surfs.iter_mut() {
                    if self.outputs.outputs().any(|o| o == l.wl) {
                        l.dirty = true;
                    }
                }
            }
            self.check_settings_file();
            self.need_tick();
            self.welcome_tick();
            self.skwd_tick();
            // ночной свет упал сам — значок в баре гаснет
            let n = self.st.night.running();
            if n != self.st.night.on {
                self.st.night.on = n;
                self.dirty(&SKind::Bar);
            }
            if now.duration_since(self.tick_60s) >= Duration::from_secs(60) {
                self.tick_60s = now;
                self.update_tick();
            }
            // ежедневная резервная копия: проверка раз в час (первая — через две минуты после старта)
            if now >= self.tick_bak_due {
                self.tick_bak_due = now + Duration::from_secs(3600);
                self.bak_tick();
            }
            if now.duration_since(self.tick_5s) >= Duration::from_secs(5) {
                self.tick_5s = now;
                self.session_tick();
                self.templates_tick();
            }
            // профиль могли сменить снаружи (powerprofilesctl, другой апплет)
            if now.duration_since(self.tick_15s) >= Duration::from_secs(15) {
                self.tick_15s = now;
                if self.st.set.on_bar("profile") {
                    crate::profile::refresh(None, self.tx.clone());
                }
            }
        }
        // уведомления и всплывашка громкости гаснут сами
        self.update_log_tick();
        if self.notif_tick() {
            self.sync_notifs();
        }
        self.dock_tick();
        self.disp_tick();
        if let Some((_, t)) = self.st.osd {
            if t.elapsed() > Duration::from_millis(1500) {
                self.st.osd = None;
                self.close_kind(&SKind::Osd);
            }
        }
    }

    pub(crate) fn sys_want(&self, hidden: bool) -> crate::sys::Want {
        let s = &self.st.set;
        let bar = |m: &str| !hidden && s.on_bar(m);
        let graph = |src: &str| s.widgets.iter().any(|w| w.on && w.kind == "graph" && w.source == src);
        let graph_cpu = s.widgets.iter().any(|w| w.on && w.kind == "graph" && !matches!(w.source.as_str(), "ram" | "temp" | "gpu" | "gpu_load" | "rx" | "tx"));
        let net_w = s.widgets.iter().any(|w| w.on && w.kind == "net");
        let sys_pop = self.st.popup_is("sys");
        let net_pop = self.st.popup_is("net");
        let net_tab = self.st.modal == Some(Modal::Settings) && self.st.settings.tab == "net";
        let wid_tab = self.st.modal == Some(Modal::Settings) && self.st.settings.tab == "widgets";
        crate::sys::Want {
            cpu: bar("cpu") || graph_cpu || sys_pop || wid_tab,
            mem: bar("ram") || graph("ram") || sys_pop || wid_tab,
            temp: bar("temp") || graph("temp") || sys_pop || wid_tab,
            gpu: self.st.sys.has_gpu && !hidden && (bar("gpu") || graph("gpu") || graph("gpu_load") || sys_pop || wid_tab),
            net_rate: bar("netspeed") || net_w || graph("rx") || graph("tx") || sys_pop || net_pop || wid_tab,
            net_link: bar("net") || net_pop || net_tab,
            disk: bar("disk") || sys_pop,
            ip: sys_pop || net_pop || net_tab,
        }
    }

    // ── простой: замок и гашение экрана ─────────────────────────────────────
    pub(crate) fn setup_idle(&mut self) {
        let cfg = (self.st.set.lock_after, self.st.set.screen_off_after);
        if cfg == self.idle_cfg && !self.idle_notes.is_empty() {
            return;
        }
        self.idle_cfg = cfg;
        for n in self.idle_notes.drain(..) {
            n.destroy();
        }
        let (Some(idle), Some(seat)) = (self.idle.clone(), self.seat.seats().next()) else { return };
        if cfg.0 > 0 {
            self.idle_notes.push(idle.get_idle_notification(cfg.0.saturating_mul(60_000), &seat, &self.qh, 0));
        }
        if cfg.1 > 0 {
            self.idle_notes.push(idle.get_idle_notification(cfg.1.saturating_mul(60_000), &seat, &self.qh, 1));
        }
    }
}
