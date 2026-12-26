// Шрифты: Tiny5 (пиксельный, чёткий на 16/24/32/48…), DotGothic16 (иероглифы), Monocraft
// (моно, тот же, что в терминале). Пиксельные рисуются без сглаживания — покрытие ≥ ½
// становится целым пикселем. Чего нет в пиксельных (эмодзи, редкие знаки) — из системного
// шрифта по fontconfig, уже со сглаживанием.

use ab_glyph::{Font, FontRef, GlyphId, PxScale, ScaleFont};
use std::collections::HashMap;
use std::process::Command;

#[derive(Clone, Copy, Hash, Eq, PartialEq, Debug)]
pub enum Kind {
    Px,
    Jp,
}

#[derive(Clone, Copy, Hash, Eq, PartialEq, Debug)]
pub struct Face {
    pub kind: Kind,
    pub px: u16,
}

pub const PX: Face = Face { kind: Kind::Px, px: 16 };
pub const PX24: Face = Face { kind: Kind::Px, px: 24 };

pub fn px(size: u16) -> Face {
    Face { kind: Kind::Px, px: size }
}
pub fn jp(size: u16) -> Face {
    Face { kind: Kind::Jp, px: size }
}

pub struct Glyph {
    pub w: i32,
    pub h: i32,
    pub left: i32,
    pub top: i32,
    pub adv: i32,
    pub cov: Vec<u8>,
}

struct Src {
    font: Option<FontRef<'static>>,
    /// ленивый запасной шрифт (CJK/emoji): читается только при первом промахе в основных шрифтах
    lazy: Option<(String, u32)>,
    /// тот же шрифт во FreeType с хинтингом (ft.rs): только у своего обычного шрифта
    ft: Option<&'static crate::ft::Face>,
    pixel: bool,
    /// множитель кегля: свой (не пиксельный) шрифт подгоняется по высоте прописных к Tiny5,
    /// чтобы вёрстка панелей не поехала
    k: f32,
}

impl Src {
    fn ensure(&mut self) -> Option<&FontRef<'static>> {
        if self.font.is_none() {
            if let Some((f, i)) = self.lazy.take() {
                self.font = load(&f, i);
            }
        }
        self.font.as_ref()
    }
}

/// пиксельный ли шрифт (по имени): такие рисуются без сглаживания и без подгонки кегля
pub fn is_pixel_family(f: &str) -> bool {
    let f = f.to_lowercase();
    ["pixel", "tiny5", "monocraft", "terminess", "dotgothic", "silkscreen", "press start", "unifont", "bitmap", "tamzen", "cozette"].iter().any(|p| f.contains(p))
}

/// высота прописной H в долях кегля
fn cap(font: &FontRef<'static>) -> Option<f32> {
    let o = font.outline(font.glyph_id('H'))?;
    Some((o.bounds.max.y - o.bounds.min.y).abs() / font.units_per_em()?)
}

/// Tiny5 из самого бинаря (фича tiny5): у модуля, поставленного без шелла, шрифта в системе может не быть
#[cfg(feature = "tiny5")]
fn embedded(srcs: &mut Vec<Src>) -> Option<usize> {
    static TINY5: &[u8] = include_bytes!("../fonts/Tiny5.ttf");
    let font = FontRef::try_from_slice(TINY5).ok()?;
    srcs.push(Src { font: Some(font), lazy: None, ft: None, pixel: true, k: 1.0 });
    Some(srcs.len() - 1)
}
#[cfg(not(feature = "tiny5"))]
fn embedded(_: &mut Vec<Src>) -> Option<usize> {
    None
}

/// высота прописной у Tiny5: по ней вёрстана разметка всех панелей. Модуль в чужой системе может
/// жить вовсе без Tiny5, а размеры должны совпасть
const TINY_CAP: f32 = 0.625;

pub struct Fonts {
    srcs: Vec<Src>,
    // индексы в srcs: порядок поиска глифа для каждого вида
    chain_px: Vec<usize>,
    chain_jp: Vec<usize>,
    scale_120: u16,
    cache: HashMap<(Face, u16, char), Option<Glyph>>,
    adv_cache: HashMap<(Face, u16, char), i32>,
    pub ellipsis: &'static str,
}

type FoundEntry = (String, Option<String>, (String, u32));

/// найденное fc-match за время жизни процесса: смена шрифта (ползунок «пиксельности» ходит
/// туда-обратно) не запускает его заново по семь раз в нити Wayland. Промахи не запоминаются:
/// только что поставленный шрифт найдётся со второй попытки
static FOUND: std::sync::Mutex<Vec<FoundEntry>> = std::sync::Mutex::new(Vec::new());

fn fc_find(pattern: &str, want: Option<&str>) -> Option<(String, u32)> {
    if let Some(hit) = FOUND.lock().ok()?.iter().find(|(p, w, _)| (p.as_str(), w.as_deref()) == (pattern, want)).map(|x| x.2.clone()) {
        return Some(hit);
    }
    let r = fc_match(pattern, want)?;
    if let Ok(mut f) = FOUND.lock() {
        f.push((pattern.to_string(), want.map(str::to_string), r.clone()));
    }
    Some(r)
}

fn fc_match(pattern: &str, want: Option<&str>) -> Option<(String, u32)> {
    let out = Command::new("fc-match").args(["-f", "%{family}\x1f%{file}\x1f%{index}", "--", pattern]).output().ok()?;
    let s = String::from_utf8_lossy(&out.stdout).to_string();
    let mut it = s.split('\x1f');
    let fam = it.next()?.to_lowercase();
    let file = it.next()?.to_string();
    let idx = it.next().and_then(|v| v.trim().parse().ok()).unwrap_or(0);
    if let Some(w) = want {
        if !fam.contains(&w.to_lowercase()) {
            return None;
        }
    }
    Some((file, idx))
}

/// Загруженные файлы живут до конца процесса. Смена шрифта повторно использует те же байты.
static LOADED: std::sync::Mutex<Vec<(String, &'static [u8])>> = std::sync::Mutex::new(Vec::new());

fn load(file: &str, idx: u32) -> Option<FontRef<'static>> {
    // у fontconfig в старших 16 битах — именованный вариант переменного шрифта: ab_glyph его не знает
    FontRef::try_from_slice_and_index(font_bytes(file)?, idx & 0xffff).ok()
}

/// ab_glyph и FreeType получают одни и те же неизменяемые байты. Файл на диске может измениться.
fn font_bytes(file: &str) -> Option<&'static [u8]> {
    const MAX_FONT: u64 = 128 << 20;
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if let Some((_, data)) = loaded.iter().find(|(f, _)| f == file) {
        return Some(data);
    }
    // Дополнительный байт обнаруживает файл, выросший после проверки метаданных.
    let bytes = crate::paths::read_capped(std::path::Path::new(file), MAX_FONT + 1)?;
    if bytes.is_empty() || bytes.len() as u64 > MAX_FONT {
        return None;
    }
    let data = Box::leak(bytes.into_boxed_slice());
    loaded.push((file.to_string(), data));
    Some(data)
}

impl Default for Fonts {
    fn default() -> Self {
        Self::new()
    }
}

impl Fonts {
    /// Tiny5 и запасные
    pub fn new() -> Fonts {
        Fonts::with("")
    }

    /// свой основной шрифт (семейство fontconfig); "" или Tiny5 — пиксельный по умолчанию
    pub fn with(family: &str) -> Fonts {
        let family = family.trim();
        let mut srcs: Vec<Src> = vec![];
        let add = |pat: &str, want: Option<&str>, pixel: bool, srcs: &mut Vec<Src>| -> Option<usize> {
            let (f, i) = fc_find(pat, want)?;
            let font = load(&f, i)?;
            srcs.push(Src { font: Some(font), lazy: None, ft: None, pixel, k: 1.0 });
            Some(srcs.len() - 1)
        };
        let add_lazy = |pat: &str, want: Option<&str>, pixel: bool, srcs: &mut Vec<Src>| -> Option<usize> {
            let (f, i) = fc_find(pat, want)?;
            srcs.push(Src { font: None, lazy: Some((f, i)), ft: None, pixel, k: 1.0 });
            Some(srcs.len() - 1)
        };
        // общее семейство (sans, serif) — что fontconfig даст; имя найденного может быть любым
        let generic = matches!(family.to_lowercase().as_str(), "sans" | "sans-serif" | "serif" | "monospace");
        let custom = if family.is_empty() || family.eq_ignore_ascii_case("tiny5") {
            None
        } else {
            let (want, pixel) = ((!generic).then_some(family), !generic && is_pixel_family(family));
            let c = add(family, want, pixel, &mut srcs);
            // свой обычный шрифт рисует FreeType с хинтингом: без него на 13–14 px текст мылится
            if let (Some(c), false, Some((f, i))) = (c, pixel, fc_find(family, want)) {
                srcs[c].ft = font_bytes(&f).and_then(|d| crate::ft::face(&f, d, i));
            }
            c
        };
        let tiny = add("Tiny5", Some("tiny5"), true, &mut srcs).or_else(|| embedded(&mut srcs));
        if let Some(c) = custom {
            if !srcs[c].pixel {
                let a = tiny.and_then(|t| srcs[t].font.as_ref().and_then(cap)).unwrap_or(TINY_CAP);
                if let Some(b) = srcs[c].font.as_ref().and_then(cap) {
                    srcs[c].k = (a / b).clamp(0.5, 1.5);
                }
            }
        }
        let dot = add("DotGothic16", Some("dotgothic"), true, &mut srcs);
        let mono = add("Monocraft", Some("monocraft"), true, &mut srcs)
            .or_else(|| add("Terminess Nerd Font Mono", Some("terminess"), true, &mut srcs));
        let sans = add("sans-serif:lang=ru", None, false, &mut srcs);
        // крупные системные CJK/emoji-коллекции (десятки МБ) грузим лениво при первом промахе
        let cjk = add_lazy("sans-serif:lang=ja", None, false, &mut srcs);
        let emoji = add_lazy("emoji", None, false, &mut srcs);
        let chain = |xs: &[Option<usize>]| -> Vec<usize> {
            let mut v: Vec<usize> = vec![];
            for x in xs.iter().flatten() {
                if !v.contains(x) {
                    v.push(*x);
                }
            }
            v
        };
        // у своего обычного шрифта недостающие буквы (кириллица у латинского) — из системного обычного того же
        // размера и с тем же хинтингом, а не пиксельные Tiny5 посреди слова
        let smooth = custom.filter(|&c| !srcs[c].pixel);
        if let (Some(c), Some(s)) = (smooth, sans) {
            if let (Some(a), Some(b)) = (srcs[c].font.as_ref().and_then(cap).map(|x| x * srcs[c].k), srcs[s].font.as_ref().and_then(cap)) {
                srcs[s].k = (a / b).clamp(0.5, 1.5);
            }
            if let Some((f, i)) = fc_find("sans-serif:lang=ru", None) {
                srcs[s].ft = font_bytes(&f).and_then(|d| crate::ft::face(&f, d, i));
            }
        }
        let chain_px = if smooth.is_some() { chain(&[custom, sans, tiny, mono, dot, cjk, emoji]) } else { chain(&[custom, tiny, mono, dot, sans, cjk, emoji]) };
        let chain_jp = chain(&[dot, tiny, cjk, sans]);
        let mut f = Fonts {
            srcs,
            chain_px,
            chain_jp,
            scale_120: 120,
            cache: HashMap::new(),
            adv_cache: HashMap::new(),
            ellipsis: "…",
        };
        if let Some(&first) = f.chain_px.first() {
            if f.srcs[first].ensure().is_some_and(|font| font.glyph_id('…').0 == 0) {
                f.ellipsis = "..";
            }
        }
        f
    }

    /// шрифты из файлов папки, без fontconfig: Tiny5.ttf и DotGothic16-Regular.ttf. Для экрана
    /// входа: семь запусков fc-match — доли секунды старта, а шрифтов из домашней папки у его
    /// пользователя нет. Нет Tiny5 — как Fonts::new()
    pub fn bundled(dir: &std::path::Path) -> Fonts {
        let file = |n: &str| load(&dir.join(n).to_string_lossy(), 0);
        let Some(tiny) = file("Tiny5.ttf") else { return Fonts::new() };
        let ellipsis = if tiny.glyph_id('…').0 == 0 { ".." } else { "…" };
        let mut srcs = vec![Src { font: Some(tiny), lazy: None, ft: None, pixel: true, k: 1.0 }];
        if let Some(d) = file("DotGothic16-Regular.ttf") {
            srcs.push(Src { font: Some(d), lazy: None, ft: None, pixel: true, k: 1.0 });
        }
        let chain_px: Vec<usize> = (0..srcs.len()).collect();
        let chain_jp: Vec<usize> = chain_px.iter().rev().copied().collect();
        Fonts { srcs, chain_px, chain_jp, scale_120: 120, cache: HashMap::new(), adv_cache: HashMap::new(), ellipsis }
    }

    pub fn set_scale(&mut self, scale_120: u16) {
        self.scale_120 = scale_120.clamp(12, 1200);
    }

    pub fn scale_120(&self) -> u16 {
        self.scale_120
    }

    fn scale_f(scale_120: u16) -> f32 {
        scale_120.clamp(12, 1200) as f32 / 120.0
    }

    fn chain(&self, k: Kind) -> &[usize] {
        match k {
            Kind::Px => &self.chain_px,
            Kind::Jp => &self.chain_jp,
        }
    }

    fn scale(font: &FontRef<'static>, em: f32) -> PxScale {
        let upem = font.units_per_em().unwrap_or(1000.0);
        PxScale::from(em * font.height_unscaled() / upem)
    }

    /// размер кегля для вида: Monocraft чёток, когда его пиксель — целый
    fn em(&self, face: Face) -> f32 {
        face.px as f32
    }

    fn primary(&self, face: Face) -> Option<&Src> {
        self.chain(face.kind).first().map(|&i| &self.srcs[i])
    }

    pub fn ascent_phys(&self, face: Face, scale_120: u16) -> i32 {
        let sf = Self::scale_f(scale_120);
        let fallback = (face.px as f32 * sf).round().max(1.0) as i32;
        match self.primary(face) {
            Some(src) if src.ft.is_some() => src.ft.and_then(|f| f.metrics(self.em(face) * src.k * sf)).map_or(fallback, |m| m.0),
            Some(src) => src.font.as_ref().map_or(fallback, |f| f.as_scaled(Self::scale(f, self.em(face) * src.k * sf)).ascent().round() as i32),
            None => fallback,
        }
    }

    pub fn line_phys(&self, face: Face, scale_120: u16) -> i32 {
        let sf = Self::scale_f(scale_120);
        let fallback = ((face.px as f32 + 4.0) * sf).round().max(1.0) as i32;
        match self.primary(face) {
            Some(src) if src.ft.is_some() => src.ft.and_then(|f| f.metrics(self.em(face) * src.k * sf)).map_or(fallback, |m| m.0 + m.1),
            Some(src) => src.font.as_ref().map_or(fallback, |f| {
                let s = f.as_scaled(Self::scale(f, self.em(face) * src.k * sf));
                (s.ascent() - s.descent()).round() as i32
            }),
            None => fallback,
        }
    }

    pub fn ascent(&self, face: Face) -> i32 {
        if self.scale_120 == 120 {
            self.ascent_phys(face, 120)
        } else {
            (self.ascent_phys(face, self.scale_120) as f32 / Self::scale_f(self.scale_120)).round() as i32
        }
    }

    pub fn line(&self, face: Face) -> i32 {
        if self.scale_120 == 120 {
            self.line_phys(face, 120)
        } else {
            (self.line_phys(face, self.scale_120) as f32 / Self::scale_f(self.scale_120)).round() as i32
        }
    }

    fn pick(&mut self, face: Face, ch: char) -> Option<(usize, GlyphId)> {
        let len = self.chain(face.kind).len();
        for pos in 0..len {
            let i = self.chain(face.kind)[pos];
            if let Some(f) = self.srcs[i].ensure() {
                let g = f.glyph_id(ch);
                if g.0 != 0 {
                    return Some((i, g));
                }
            }
        }
        None
    }

    pub fn advance_phys(&mut self, face: Face, scale_120: u16, ch: char) -> i32 {
        let scale_120 = scale_120.clamp(12, 1200);
        if let Some(a) = self.adv_cache.get(&(face, scale_120, ch)) {
            return *a;
        }
        let sf = Self::scale_f(scale_120);
        let fallback = if scale_120 == 120 {
            (face.px / 2) as i32
        } else {
            ((face.px as f32 / 2.0) * sf).round().max(1.0) as i32
        };
        let a = match self.pick(face, ch) {
            Some((i, g)) => {
                let src = &self.srcs[i];
                let em = self.em(face) * src.k * sf;
                if let Some(a) = src.ft.and_then(|f| f.advance(em, ch)) {
                    a
                } else if let Some(f) = src.font.as_ref() {
                    f.as_scaled(Self::scale(f, em)).h_advance(g).round() as i32
                } else {
                    fallback
                }
            }
            None => fallback,
        };
        if self.adv_cache.len() > 6000 {
            self.adv_cache.retain(|k, _| (k.2 as u32) < 0x500);
        }
        self.adv_cache.insert((face, scale_120, ch), a);
        a
    }

    pub fn advance(&mut self, face: Face, ch: char) -> i32 {
        if self.scale_120 == 120 {
            self.advance_phys(face, 120, ch)
        } else {
            (self.advance_phys(face, self.scale_120, ch) as f32 / Self::scale_f(self.scale_120)).round() as i32
        }
    }

    pub fn glyph_scaled(&mut self, face: Face, scale_120: u16, ch: char) -> Option<&Glyph> {
        let scale_120 = scale_120.clamp(12, 1200);
        if !self.cache.contains_key(&(face, scale_120, ch)) {
            let g = self.raster_scaled(face, scale_120, ch);
            self.cache.insert((face, scale_120, ch), g);
            if self.cache.len() > 6000 {
                // редкие знаки не копим бесконечно
                self.cache.retain(|k, _| (k.2 as u32) < 0x500);
            }
        }
        self.cache.get(&(face, scale_120, ch)).and_then(|g| g.as_ref())
    }

    pub fn glyph(&mut self, face: Face, ch: char) -> Option<&Glyph> {
        self.glyph_scaled(face, self.scale_120, ch)
    }

    fn raster_scaled(&mut self, face: Face, scale_120: u16, ch: char) -> Option<Glyph> {
        let adv = self.advance_phys(face, scale_120, ch);
        let (i, gid) = match self.pick(face, ch) {
            Some(x) => x,
            None => {
                // нет нигде — пустой квадратик нужной ширины
                return Some(Glyph { w: 0, h: 0, left: 0, top: 0, adv, cov: vec![] });
            }
        };
        let sf = Self::scale_f(scale_120);
        let src = &self.srcs[i];
        let em = self.em(face) * src.k * sf;
        if let Some(g) = src.ft.and_then(|f| f.glyph(em, ch)) {
            return Some(Glyph { adv, ..g });
        }
        let Some(font) = src.font.as_ref() else {
            return Some(Glyph { w: 0, h: 0, left: 0, top: 0, adv, cov: vec![] });
        };
        let scale = Self::scale(font, em);
        let glyph = gid.with_scale_and_position(scale, ab_glyph::point(0.0, 0.0));
        let Some(og) = font.outline_glyph(glyph) else {
            return Some(Glyph { w: 0, h: 0, left: 0, top: 0, adv, cov: vec![] });
        };
        let b = og.px_bounds();
        let w = b.width().ceil().clamp(0.0, 4096.0) as i32;
        let h = b.height().ceil().clamp(0.0, 4096.0) as i32;
        let len = (w as usize).checked_mul(h as usize)?;
        let mut cov = vec![0u8; len];
        let pixel = src.pixel;
        let wu = w as usize;
        og.draw(|x, y, c| {
            if let Some(idx) = (y as usize).checked_mul(wu).and_then(|r| r.checked_add(x as usize)) {
                if idx < cov.len() {
                    cov[idx] = if pixel {
                        if c >= 0.5 { 255 } else { 0 }
                    } else {
                        (c.clamp(0.0, 1.0) * 255.0) as u8
                    };
                }
            }
        });
        Some(Glyph { w, h, left: b.min.x.round() as i32, top: b.min.y.round() as i32, adv, cov })
    }

    pub fn width_phys(&mut self, face: Face, scale_120: u16, s: &str) -> i32 {
        s.chars().filter(|c| *c != '\n').map(|c| self.advance_phys(face, scale_120, c)).sum()
    }

    pub fn width(&mut self, face: Face, s: &str) -> i32 {
        if self.scale_120 == 120 {
            self.width_phys(face, 120, s)
        } else {
            (self.width_phys(face, self.scale_120, s) as f32 / Self::scale_f(self.scale_120)).ceil() as i32
        }
    }

    fn max_phys(&self, max: i32) -> i32 {
        if self.scale_120 == 120 {
            max
        } else {
            (max as f32 * Self::scale_f(self.scale_120)).floor() as i32
        }
    }

    /// строка, урезанная до max px с многоточием; влезает — как есть
    pub fn elide(&mut self, face: Face, s: &str, max: i32) -> String {
        let s120 = self.scale_120;
        let max_p = self.max_phys(max);
        if self.width_phys(face, s120, s) <= max_p {
            return s.to_string();
        }
        let e = self.ellipsis;
        let ew = self.width_phys(face, s120, e);
        let mut w = 0;
        let mut out = String::new();
        for ch in s.chars() {
            let a = self.advance_phys(face, s120, ch);
            if w + a + ew > max_p {
                break;
            }
            w += a;
            out.push(ch);
        }
        out.push_str(e);
        out
    }

    pub fn wrap(&mut self, face: Face, s: &str, max: i32, max_lines: usize) -> Vec<String> {
        let s120 = self.scale_120;
        let max_p = self.max_phys(max);
        let mut lines: Vec<String> = vec![];
        let space = self.advance_phys(face, s120, ' ');
        'outer: for para in s.split('\n') {
            let mut cur = String::new();
            let mut cw = 0;
            for word in para.split(' ') {
                let ww = self.width_phys(face, s120, word);
                if cw > 0 && cw + space + ww > max_p {
                    lines.push(std::mem::take(&mut cur));
                    cw = 0;
                    if lines.len() >= max_lines {
                        break 'outer;
                    }
                }
                if ww > max_p {
                    // длинное слово режем по буквам
                    for ch in word.chars() {
                        let a = self.advance_phys(face, s120, ch);
                        if cw + a > max_p && cw > 0 {
                            lines.push(std::mem::take(&mut cur));
                            cw = 0;
                            if lines.len() >= max_lines {
                                break 'outer;
                            }
                        }
                        cur.push(ch);
                        cw += a;
                    }
                    continue;
                }
                if cw > 0 {
                    cur.push(' ');
                    cw += space;
                }
                cur.push_str(word);
                cw += ww;
            }
            lines.push(cur);
            if lines.len() >= max_lines {
                break;
            }
        }
        if lines.len() >= max_lines {
            // последняя строка — с многоточием, если текст не влез
            let total: usize = lines.iter().map(|l| l.chars().count()).sum();
            if total + lines.len() < s.chars().count() {
                let last = lines.pop().unwrap_or_default();
                let el = self.elide(face, &(last + " "), max);
                lines.push(el);
            }
        }
        lines
    }

    pub fn wrap_height(&mut self, face: Face, s: &str, max: i32, max_lines: usize) -> i32 {
        self.wrap(face, s, max, max_lines).len() as i32 * (self.line(face) + 2)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn scaled_glyphs_width_and_elide() {
        let mut f = Fonts::new();
        f.set_scale(120);
        let h1 = f.glyph_scaled(PX, 120, 'A').map(|g| g.h).unwrap_or(0);
        let w1 = f.width_phys(PX, 120, "Hello World");
        let l1 = f.line(PX);

        let h125 = f.glyph_scaled(PX, 150, 'A').map(|g| g.h).unwrap_or(0);
        let w125 = f.width_phys(PX, 150, "Hello World");
        let h2 = f.glyph_scaled(PX, 240, 'A').map(|g| g.h).unwrap_or(0);
        let w2 = f.width_phys(PX, 240, "Hello World");

        assert!(h1 > 0 && w1 > 0 && l1 > 0);
        assert!(h125 >= h1 && w125 > w1);
        assert!(h2 >= h125 && w2 > w125);

        f.set_scale(150);
        let lw = f.width(PX, "Hello World");
        assert!((lw as f32 * 1.25).ceil() as i32 >= w125);
        let max_log = 40;
        let el = f.elide(PX, "Hello World Testing Elide", max_log);
        assert!(el.ends_with(f.ellipsis));
        assert!(f.width_phys(PX, 150, &el) <= (max_log as f32 * 1.25).floor() as i32);

        f.set_scale(240);
        assert_eq!(f.scale_120(), 240);
        assert!((f.width(PX, "Hello World") as f32 * 2.0).ceil() as i32 >= w2);
    }
}
