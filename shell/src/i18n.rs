// Язык интерфейса: русский (исходный) или английский. Надписи в коде пишутся по-русски;
// при английском текст подменяется по таблице прямо при отрисовке (ui.text*), поэтому язык
// переключается на лету. Строки с подстановками — макросом tf!("…", "…", "…", args).
// Остальные языки — таблицы в shell/locales/*.tsv (встроены через include_str!).
// Какой язык — решает yami_px::i18n (общий выбор для всех программ).

use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Mutex, OnceLock};

pub use yami_px::i18n::{code, en, pt_br, set, translated};
use yami_px::i18n::{lookup, parse_tsv_static};

/// `shot`: собирать надписи, которые остались без перевода
static AUDIT: AtomicBool = AtomicBool::new(false);
static MISSED: Mutex<Vec<String>> = Mutex::new(Vec::new());

/// перевод целой надписи (английский по locales/en.tsv, остальные — от английского); нет — как есть
pub fn tr(s: &str) -> &str {
    if !translated() {
        return s;
    }
    let found = lookup(table(), s);
    let english = found.unwrap_or(s);
    let out = select(s, english);
    if AUDIT.load(Ordering::Relaxed) {
        // без перевода: русская надпись не из таблицы; у португальского — ещё и нет строки в его таблице
        // (остальные языки переводятся по частям: без строки — английская)
        let known = found.is_some();
        // названия языков (Русский, Українська) не переводятся нарочно
        let name = yami_px::i18n::LANGS.iter().any(|l| l.1 == s);
        // украинский сам кириллица: там выдаёт русский только буква, которой в нём нет (ы э ъ ё)
        let ru = if code() == "uk" { s.chars().any(|c| matches!(c, 'ы' | 'э' | 'ъ' | 'ё' | 'Ы' | 'Э' | 'Ё')) } else { s.chars().any(|c| matches!(c, 'а'..='я' | 'А'..='Я' | 'ё' | 'Ё')) };
        let missing = (!known && !name && ru) || (pt_br() && known && !lang_table().is_some_and(|t| lookup(t, english).is_some()));
        if missing {
            if let Ok(mut m) = MISSED.lock() {
                if !m.iter().any(|x| x == out) {
                    m.push(out.to_string());
                }
            }
        }
    }
    out
}

/// пара прямо в коде (клавиши, doctor): русская и английская, остальные языки — по английской
pub fn select<'a>(ru: &'a str, en: &'a str) -> &'a str {
    if !translated() {
        return ru;
    }
    lang_table().and_then(|t| lookup(t, en)).unwrap_or(en)
}

pub fn audit(on: bool) {
    AUDIT.store(on, Ordering::Relaxed);
}

/// надписи без перевода с прошлого вызова
pub fn take_missed() -> Vec<String> {
    MISSED.lock().map(|mut m| std::mem::take(&mut *m)).unwrap_or_default()
}

/// строка с подстановками: русский, английский и португальский шаблоны рядом (литералы: Rust
/// проверяет аргументы при сборке); остальные языки — по английскому шаблону и таблице языка (localize)
#[macro_export]
macro_rules! tf {
    ($ru:literal, $en:literal, $pt:literal $(, $a:expr)* $(,)?) => {
        if $crate::i18n::pt_br() {
            format!($pt $(, $a)*)
        } else if $crate::i18n::translated() {
            $crate::i18n::localize($en, format!($en $(, $a)*))
        } else {
            format!($ru $(, $a)*)
        }
    };
}

type Map = Vec<(&'static str, &'static str)>;

fn table() -> &'static [(&'static str, &'static str)] {
    static T: OnceLock<Map> = OnceLock::new();
    T.get_or_init(|| parse_tsv_static(include_str!("../locales/en.tsv")))
}

/// таблица текущего языка от английского (португальский и остальные); у русского и английского её нет
fn lang_table() -> Option<&'static [(&'static str, &'static str)]> {
    static T: [OnceLock<Map>; 6] = [const { OnceLock::new() }; 6];
    let (i, raw): (usize, &'static str) = match code() {
        "pt-BR" => (0, include_str!("../locales/pt_br.tsv")),
        "es" => (1, include_str!("../locales/es.tsv")),
        "de" => (2, include_str!("../locales/de.tsv")),
        "fr" => (3, include_str!("../locales/fr.tsv")),
        "uk" => (4, include_str!("../locales/uk.tsv")),
        "pl" => (5, include_str!("../locales/pl.tsv")),
        _ => return None,
    };
    Some(T[i].get_or_init(|| parse_tsv_static(raw)))
}

/// строка tf! на языке без своего шаблона в коде: out собрана по английскому шаблону en, значения
/// переезжают в шаблон языка (yami_px::i18n::refill); нет строки в таблице — остаётся английская
pub fn localize(en: &str, out: String) -> String {
    match lang_table().and_then(|t| lookup(t, en)) {
        Some(to) => yami_px::i18n::refill(en, &out, to).unwrap_or(out),
        None => out,
    }
}
