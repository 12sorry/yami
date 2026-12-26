// Статическая проверка переводов: у каждой русской строки в коде есть перевод. Шелл и окно настройки, либо
// папки исходников из аргументов (tools/check-modules.sh передаёт папку каждого модуля). Строка проходит, если
// она ключ PAIRS в i18n.rs, русская часть tf!("…", "…", "…") или стоит в строке с пометкой `// i18n-ok`. В файле с
// `// i18n: inline pairs` русская строка проходит и когда следующая в строке — её английский двойник. Португальский:
// у каждого английского значения есть строка в i18n_pt_br.rs, а tf! хранит те же {поля}. Ловит и дубли ключей,
// и кириллицу в английском или португальском. Живая половина — `shot --lang en` и `--lang pt-BR` каждой программы.

use regex::Regex;
use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::LazyLock;

const S: &str = r#""((?:[^"\\]|\\.)*)""#;
static CYR: LazyLock<Regex> = LazyLock::new(|| Regex::new("[а-яА-ЯёЁ]").unwrap());
static LIT: LazyLock<Regex> = LazyLock::new(|| Regex::new(S).unwrap());
static PAIR: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"(?m)^\s*\({S}, {S}\),")).unwrap());
static TEMPLATE: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"tf!\(\s*{S}\s*,\s*{S}\s*,\s*{S}")).unwrap());
static TWO: LazyLock<Regex> = LazyLock::new(|| Regex::new(&format!(r"^{S}\s*,\s*{S}")).unwrap());
static TF_END: LazyLock<Regex> = LazyLock::new(|| Regex::new(r"tf!\(\s*$").unwrap());

fn native(s: &str) -> bool {
    s == "Русский"
}

/// {поля} формата: одиночные скобки, не {{ и не }}
fn fields(s: &str) -> Vec<String> {
    let b = s.as_bytes();
    let mut out = vec![];
    let mut i = 0;
    while i < b.len() {
        if b[i] == b'{' && (i == 0 || b[i - 1] != b'{') && b.get(i + 1) != Some(&b'{') {
            if let Some(j) = (i + 1..b.len()).find(|&j| b[j] == b'{' || b[j] == b'}') {
                if b[j] == b'}' && b.get(j + 1) != Some(&b'}') {
                    out.push(s[i..=j].to_string());
                    i = j + 1;
                    continue;
                }
            }
        }
        i += 1;
    }
    out
}

/// строка без её // комментария (содержимое строк остаётся; учитываются экранированные `\\`)
fn code_part(line: &str) -> String {
    let (mut out, mut instr, mut esc) = (String::new(), false, false);
    for (at, c) in line.char_indices() {
        if !instr && line[at..].starts_with("//") {
            break;
        }
        if instr {
            if esc {
                esc = false;
            } else if c == '\\' {
                esc = true;
            } else if c == '"' {
                instr = false;
            }
        } else if c == '"' {
            instr = true;
        }
        out.push(c);
    }
    out
}

fn unescape_rust(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('"') => out.push('"'),
                Some('\\') => out.push('\\'),
                Some('\'') => out.push('\''),
                Some('0') => out.push('\0'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn escape_tsv(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            _ => out.push(c),
        }
    }
    out
}

fn unescape_tsv(s: &str) -> String {
    if !s.contains('\\') {
        return s.to_string();
    }
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars();
    while let Some(c) = chars.next() {
        if c == '\\' {
            match chars.next() {
                Some('n') => out.push('\n'),
                Some('t') => out.push('\t'),
                Some('r') => out.push('\r'),
                Some('\\') => out.push('\\'),
                Some(other) => {
                    out.push('\\');
                    out.push(other);
                }
                None => out.push('\\'),
            }
        } else {
            out.push(c);
        }
    }
    out
}

fn parse_tsv(text: &str) -> Vec<(String, String)> {
    let mut out = vec![];
    for line in text.split('\n') {
        let line = line.strip_suffix('\r').unwrap_or(line);
        if line.is_empty() || (line.starts_with('#') && !line.contains('\t')) {
            continue;
        }
        if let Some((k, v)) = line.split_once('\t') {
            out.push((unescape_tsv(k), unescape_tsv(v)));
        }
    }
    out
}

fn locales_dir(src: &Path) -> Option<PathBuf> {
    let d = src.parent()?.join("locales");
    d.is_dir().then_some(d)
}

fn lang_file(src: &Path, code: &str) -> PathBuf {
    let slug = code.to_ascii_lowercase().replace('-', "_");
    match locales_dir(src) {
        Some(loc) => loc.join(format!("{slug}.tsv")),
        None => src.join(format!("i18n_{slug}.rs")),
    }
}

fn read_pairs(src: &Path, code: &str) -> Vec<(String, String)> {
    let p = lang_file(src, code);
    let text = std::fs::read_to_string(&p).unwrap_or_default();
    if p.extension().is_some_and(|e| e == "tsv") {
        parse_tsv(&text)
    } else {
        pairs_of(&text)
    }
}

fn pairs_of(text: &str) -> Vec<(String, String)> {
    PAIR.captures_iter(text).map(|m| (unescape_rust(&m[1]), unescape_rust(&m[2]))).collect()
}

fn rs_files(dir: &Path) -> Vec<PathBuf> {
    let mut out = vec![];
    let Ok(rd) = std::fs::read_dir(dir) else { return out };
    let mut entries: Vec<PathBuf> = rd.flatten().map(|e| e.path()).collect();
    entries.sort();
    for p in entries {
        if p.is_dir() {
            out.extend(rs_files(&p));
        } else if p.extension().is_some_and(|x| x == "rs") {
            let fname = p.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
            if fname == "i18n.rs" || fname.starts_with("i18n_") {
                continue;
            }
            if fname == "mod.rs" && p.parent().and_then(Path::file_name).is_some_and(|n| n == "i18n") {
                continue;
            }
            out.push(p);
        }
    }
    out
}

fn check(src: &Path) -> (Vec<String>, usize) {
    let loc = locales_dir(src);
    let has_table = loc.as_ref().is_some_and(|d| d.join("en.tsv").exists()) || src.join("i18n.rs").exists();
    let en_label = if loc.is_some() { "locales/en.tsv" } else { "i18n.rs" };
    let pt_label = if loc.is_some() { "locales/pt_br.tsv" } else { "i18n_pt_br.rs" };
    let (mut problems, mut seen): (Vec<String>, HashMap<String, String>) = (vec![], HashMap::new());
    let name = src.file_name().map(|n| n.to_string_lossy().to_string()).unwrap_or_default();
    let en_pairs = if has_table { read_pairs(src, "en") } else { vec![] };
    for (ru, en) in en_pairs {
        if let Some(old) = seen.get(&ru) {
            // тот же перевод дважды — мусор в таблице, другой — неясно, какой победит
            problems.push(format!("{name}/{en_label}: duplicate key «{ru}»: «{old}» / «{en}»"));
        }
        if CYR.is_match(&en) && !native(&en) {
            problems.push(format!("{en_label}: English value of «{ru}» is Cyrillic: «{en}»"));
        }
        seen.insert(ru, en);
    }
    let parent2 = src.parent().and_then(Path::parent).unwrap_or(src);
    let rel = src.strip_prefix(parent2).map(|p| p.display().to_string()).unwrap_or_default();
    let mut portuguese: HashSet<String> = HashSet::new();
    let pt_pairs = if has_table { read_pairs(src, "pt-BR") } else { vec![] };
    for (en, pt) in pt_pairs {
        if portuguese.contains(&en) {
            problems.push(format!("{rel}/{pt_label}: duplicate key «{en}»"));
        }
        if CYR.is_match(&pt) && !native(&pt) {
            problems.push(format!("{rel}/{pt_label}: Portuguese of «{en}» is Cyrillic: «{pt}»"));
        }
        if fields(&en) != fields(&pt) {
            problems.push(format!("{rel}/{pt_label}: placeholders differ for «{en}»"));
        }
        portuguese.insert(en);
    }
    for en in seen.values().collect::<BTreeSet<_>>() {
        if !portuguese.contains(en) {
            problems.push(format!("{rel}/{pt_label}: no Portuguese for «{en}»"));
        }
    }
    for f in rs_files(src) {
        let fname = f.strip_prefix(src).unwrap_or(&f).display().to_string();
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        let inline = text.contains("// i18n: inline pairs");
        for (idx, line) in text.lines().enumerate() {
            let n = idx + 1;
            if line.contains("i18n-ok") {
                continue;
            }
            let code = code_part(line);
            if inline {
                // tf! несёт свой португальский шаблон: каталог нужен только остальным парам
                let own: HashSet<(String, String)> = TEMPLATE.captures_iter(&code).map(|m| (unescape_rust(&m[1]), unescape_rust(&m[2]))).collect();
                for (p, _) in code.match_indices('"') {
                    let Some(m) = TWO.captures(&code[p..]) else { continue };
                    let (ru, en) = (unescape_rust(&m[1]), unescape_rust(&m[2]));
                    if has_table && CYR.is_match(&ru) && !en.is_empty() && !CYR.is_match(&en) && !portuguese.contains(&en) && !own.contains(&(ru, en.clone())) {
                        problems.push(format!("{rel}/{fname}:{n}: no Portuguese for the inline «{en}»"));
                    }
                }
            }
            for m in TEMPLATE.captures_iter(&code) {
                let (en, pt) = (unescape_rust(&m[2]), unescape_rust(&m[3]));
                if fields(&en) != fields(&pt) {
                    problems.push(format!("{rel}/{fname}:{n}: tf! placeholders differ between English and Portuguese"));
                }
                if CYR.is_match(&pt) {
                    problems.push(format!("{rel}/{fname}:{n}: the Portuguese tf! template is Cyrillic"));
                }
            }
            let lits: Vec<_> = LIT.captures_iter(&code).collect();
            for (j, m) in lits.iter().enumerate() {
                let s = unescape_rust(&m[1]);
                if !CYR.is_match(&s) || seen.contains_key(&s) {
                    continue;
                }
                let whole = m.get(0).map_or(0..0, |x| x.range());
                if inline {
                    if let Some(next) = lits.get(j + 1) {
                        let nw = next.get(0).map_or(0, |x| x.start());
                        if !CYR.is_match(&unescape_rust(&next[1])) && code[whole.end..nw].trim() == "," {
                            continue;
                        }
                    }
                }
                if TF_END.is_match(&code[..whole.start]) {
                    continue;
                }
                problems.push(format!("{rel}/{fname}:{n}: no translation for «{s}»"));
            }
        }
    }
    (problems, seen.len())
}

pub fn run(args: &[String]) -> i32 {
    let root = crate::root().join("shell");
    let dirs: Vec<PathBuf> = if args.is_empty() { vec![root.join("src"), root.join("agents/src")] } else { args.iter().map(|a| Path::new(a).canonicalize().unwrap_or_else(|_| PathBuf::from(a))).collect() };
    let (mut problems, mut n) = (vec![], 0);
    for d in &dirs {
        let (p, k) = check(d);
        problems.extend(p);
        n += k;
    }
    let (p, langs) = coverage(&dirs);
    problems.extend(p);
    // установщик — вместе с шеллом (без аргументов), у модулей его нет
    let langs = if args.is_empty() {
        let (p, inst) = installer();
        problems.extend(p);
        [langs, inst].into_iter().filter(|s| !s.is_empty()).collect::<Vec<_>>().join("; ")
    } else {
        langs
    };
    for p in &problems {
        println!("{p}");
    }
    if !problems.is_empty() {
        eprintln!("check-i18n: {} problem(s). Add pairs to PAIRS in that crate's i18n.rs, use tf!(ru, en, pt, …), give each English text its line in i18n_pt_br.rs, or mark intentional Russian with // i18n-ok", problems.len());
        return 1;
    }
    println!("check-i18n: ok ({n} pairs){}", if langs.is_empty() { String::new() } else { format!("; {langs}") });
    0
}

/// языки, которые переводятся по частям: таблица locales/<код>.tsv (или i18n_<код>.rs у модулей)
/// от английского; строки без перевода показываются по-английски, проверка только считает процент.
const PARTIAL: &[&str] = &["es", "de", "fr", "uk", "pl"];

fn sorted_fields(s: &str) -> Vec<String> {
    let mut f = fields(s);
    f.sort();
    f
}

/// английские строки, нужные языку: ключи португальской таблицы (в ней есть каждая надпись) и
/// английские шаблоны tf!
/// самоназвания языков кириллицей (Русский) не переводят
fn needed(src: &Path) -> BTreeSet<String> {
    let mut n: BTreeSet<String> = read_pairs(src, "pt-BR").into_iter().map(|p| p.0).filter(|k| !CYR.is_match(k)).collect();
    for f in rs_files(src) {
        let text = std::fs::read_to_string(&f).unwrap_or_default();
        for m in TEMPLATE.captures_iter(&text) {
            n.insert(unescape_rust(&m[2]));
        }
    }
    n
}

/// ошибки таблицы языка (дубли, другие {поля}, кириллица не в украинском) и сколько нужных строк в ней есть
fn partial(src: &Path, code: &str, need: &BTreeSet<String>) -> (Vec<String>, usize) {
    let path = lang_file(src, code);
    let label = path.display().to_string();
    let mut problems = vec![];
    let mut have: HashSet<String> = HashSet::new();
    for (en, tr) in read_pairs(src, code) {
        if have.contains(&en) {
            problems.push(format!("{label}: duplicate key «{en}»"));
        }
        if sorted_fields(&en) != sorted_fields(&tr) {
            problems.push(format!("{label}: placeholders differ for «{en}»"));
        }
        if code != "uk" && CYR.is_match(&tr) {
            problems.push(format!("{label}: «{en}» is Cyrillic: «{tr}»"));
        }
        have.insert(en);
    }
    (problems, need.iter().filter(|e| have.contains(*e)).count())
}

fn dir_arg(args: &[String], i: usize) -> PathBuf {
    args.get(i).map(PathBuf::from).unwrap_or_else(|| crate::root().join("shell/src"))
}

/// строки языка, которых нет в его таблице: «номер<TAB>английский» (номера — для i18n-add)
fn missing(src: &Path, code: &str) -> Vec<String> {
    let have: HashSet<String> = read_pairs(src, code).into_iter().map(|p| p.0).collect();
    needed(src).into_iter().filter(|e| !have.contains(e)).collect()
}

pub fn todo(args: &[String]) -> i32 {
    let Some(code) = args.first().filter(|c| PARTIAL.contains(&c.as_str())) else {
        eprintln!("i18n-todo: CODE is one of {}", PARTIAL.join(" "));
        return 2;
    };
    // «installer» вместо папки — строки установщика (installer/lang/<код>.sh)
    let list = if args.get(1).is_some_and(|a| a == "installer") { installer_missing(code) } else { missing(&dir_arg(args, 1), code) };
    for (i, e) in list.iter().enumerate() {
        println!("{}\t{e}", i + 1);
    }
    0
}

pub fn add(args: &[String]) -> i32 {
    let (Some(code), Some(file)) = (args.first().filter(|c| PARTIAL.contains(&c.as_str())), args.get(1)) else {
        eprintln!("i18n-add: CODE FILE [DIR], CODE is one of {}", PARTIAL.join(" "));
        return 2;
    };
    if args.get(2).is_some_and(|a| a == "installer") {
        return installer_add(code, file);
    }
    let src = dir_arg(args, 2);
    let path = lang_file(&src, code);
    let is_tsv = path.extension().is_some_and(|e| e == "tsv");
    let list = missing(&src, code);
    let quote = Regex::new(r#"(^|[^\\])""#).unwrap();
    let (mut rows, mut bad) = (vec![], 0);
    for line in std::fs::read_to_string(file).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()) {
        let Some((n, tr)) = line.split_once('\t') else {
            eprintln!("i18n-add: no tab: {line}");
            bad += 1;
            continue;
        };
        let Some(en) = n.trim().parse::<usize>().ok().and_then(|n| list.get(n.wrapping_sub(1))) else {
            eprintln!("i18n-add: no string number {n}");
            bad += 1;
            continue;
        };
        // пробелы по краям — часть надписи (как у английской), только конец строки файла — нет
        let tr = tr.trim_end_matches(['\r', '\n']);
        let why = if tr.trim().is_empty() {
            "empty"
        } else if !is_tsv && quote.is_match(tr) {
            "a bare quote"
        } else if sorted_fields(en) != sorted_fields(tr) {
            "placeholders differ"
        } else if *code != "uk" && CYR.is_match(tr) {
            "Cyrillic"
        } else {
            ""
        };
        if !why.is_empty() {
            eprintln!("i18n-add: {n}: {why}: «{en}» → «{tr}»");
            bad += 1;
            continue;
        }
        if is_tsv {
            rows.push(format!("{}\t{}\n", escape_tsv(en), escape_tsv(tr)));
        } else {
            rows.push(format!("    (\"{en}\", \"{tr}\"),\n"));
        }
    }
    let text = std::fs::read_to_string(&path).unwrap_or_default();
    let out = if is_tsv {
        let sep = if text.is_empty() || text.ends_with('\n') { "" } else { "\n" };
        format!("{text}{sep}{}", rows.concat())
    } else {
        let Some(end) = text.rfind("];") else {
            eprintln!("i18n-add: {} has no table", path.display());
            return 1;
        };
        format!("{}{}{}", &text[..end], rows.concat(), &text[end..])
    };
    if std::fs::write(&path, out).is_err() {
        eprintln!("i18n-add: cannot write {}", path.display());
        return 1;
    }
    println!("i18n-add: {} added to {}, {bad} refused, {} left", rows.len(), path.display(), list.len().saturating_sub(rows.len()));
    i32::from(bad > 0)
}

/// у частичных языков — только процент; ошибки в их таблицах — настоящие ошибки
fn coverage(dirs: &[PathBuf]) -> (Vec<String>, String) {
    let mut problems = vec![];
    let mut line = vec![];
    for code in PARTIAL {
        let (mut got, mut all) = (0, 0);
        for d in dirs {
            if !lang_file(d, code).exists() {
                continue;
            }
            let need = needed(d);
            let (p, k) = partial(d, code, &need);
            problems.extend(p);
            got += k;
            all += need.len();
        }
        if let Some(pct) = (got * 100).checked_div(all) {
            line.push(format!("{code} {pct}%"));
        }
    }
    (problems, line.join(", "))
}

/// установщик: английские строки t "рус" "eng" ["port"] (подстановки — только {} и значения после шаблонов)
/// и названия из массивов *_EN=(…), по порядку в файлах; плюс ошибки в самих вызовах
fn installer_needed() -> (Vec<String>, Vec<String>) {
    let root = crate::root();
    let call = Regex::new(&format!(r"(?:^|[\s(;|&])t {S} {S}")).unwrap();
    let arr = Regex::new(r"^[A-Z]+_EN=\(([^)]*)\)").unwrap();
    let mut files = vec![root.join("install.sh")];
    let mut parts: Vec<PathBuf> = std::fs::read_dir(root.join("installer")).map(|rd| rd.flatten().map(|e| e.path()).filter(|p| p.extension().is_some_and(|x| x == "sh")).collect()).unwrap_or_default();
    parts.sort();
    files.extend(parts);
    let (mut problems, mut need, mut seen) = (vec![], vec![], HashSet::new());
    let mut push = |s: String| {
        if seen.insert(s.clone()) {
            need.push(s);
        }
    };
    for f in &files {
        let name = f.strip_prefix(&root).unwrap_or(f).display().to_string();
        for (i, line) in std::fs::read_to_string(f).unwrap_or_default().lines().enumerate() {
            if line.trim_start().starts_with('#') {
                continue;
            }
            for m in call.captures_iter(line) {
                if m[2].starts_with("${") && m[2].contains("_EN[") {
                    // название из массива *_EN — строки массива учтены ниже
                } else if m[2].contains('$') {
                    problems.push(format!("{name}:{}: «{}»: a variable inside the text, use {{}} and pass the value after the three texts", i + 1, &m[2]));
                } else {
                    push(m[2].to_string());
                }
            }
            if let Some(m) = arr.captures(line) {
                m[1].split_whitespace().for_each(|s| push(s.to_string()));
            }
        }
    }
    (problems, need)
}

fn installer_table(code: &str) -> PathBuf {
    crate::root().join(format!("installer/lang/{code}.sh"))
}

/// строки таблицы installer/lang/<код>.sh: (английский, перевод); строка не по форме — Err(она)
fn installer_rows(text: &str) -> Vec<Result<(String, String), String>> {
    let row = Regex::new(&format!(r"^  \[{S}\]={S}$")).unwrap();
    text.lines()
        .filter(|l| !l.starts_with('#') && *l != "TR=(" && *l != ")")
        .map(|l| row.captures(l).map(|m| (m[1].to_string(), m[2].to_string())).ok_or_else(|| l.to_string()))
        .collect()
}

/// что не так с переводом строки установщика (пусто — годится): bash раскрыл бы $ и `, кавычка закрыла бы строку
fn installer_bad(code: &str, en: &str, tr: &str) -> &'static str {
    if tr.trim().is_empty() {
        "empty"
    } else if tr.contains(['$', '`', '"', '\\']) {
        "a quote, $, ` or \\ (bash would read it)"
    } else if en.matches("{}").count() != tr.matches("{}").count() {
        "{} differ"
    } else if code != "uk" && CYR.is_match(tr) {
        "Cyrillic"
    } else {
        ""
    }
}

/// строки установщика, которых нет в таблице языка, по порядку
fn installer_missing(code: &str) -> Vec<String> {
    let have: HashSet<String> = installer_rows(&std::fs::read_to_string(installer_table(code)).unwrap_or_default()).into_iter().flatten().map(|r| r.0).collect();
    installer_needed().1.into_iter().filter(|e| !have.contains(e)).collect()
}

/// i18n-add … installer: «номер<TAB>перевод» → строки перед закрывающей «)» таблицы
fn installer_add(code: &str, file: &str) -> i32 {
    let list = installer_missing(code);
    let (mut rows, mut bad) = (vec![], 0);
    for line in std::fs::read_to_string(file).unwrap_or_default().lines().filter(|l| !l.trim().is_empty()) {
        let Some((n, tr)) = line.split_once('\t') else {
            eprintln!("i18n-add: no tab: {line}");
            bad += 1;
            continue;
        };
        let Some(en) = n.trim().parse::<usize>().ok().and_then(|n| list.get(n.wrapping_sub(1))) else {
            eprintln!("i18n-add: no string number {n}");
            bad += 1;
            continue;
        };
        let tr = tr.trim_end_matches(['\r', '\n']);
        match installer_bad(code, en, tr) {
            "" => rows.push(format!("  [\"{en}\"]=\"{tr}\"\n")),
            why => {
                eprintln!("i18n-add: {n}: {why}: «{en}» → «{tr}»");
                bad += 1;
            }
        }
    }
    let path = installer_table(code);
    let name = match code { "es" => "Español", "de" => "Deutsch", "fr" => "Français", "uk" => "Українська", "pl" => "Polski", c => c };
    let text = std::fs::read_to_string(&path).unwrap_or_else(|_| {
        format!("# {name}: the installer's lines keyed by the English text (t in installer/ui.sh, lang_load).\n# A line missing here shows in English; yami-dev check-i18n checks the keys and the {{}} of each line.\n# shellcheck shell=bash disable=SC2034\nTR=(\n)\n")
    });
    let Some(end) = text.rfind("\n)") else {
        eprintln!("i18n-add: {} has no table", path.display());
        return 1;
    };
    let out = format!("{}\n{}{}", &text[..end], rows.concat(), &text[end + 1..]);
    if std::fs::write(&path, out).is_err() {
        eprintln!("i18n-add: cannot write {}", path.display());
        return 1;
    }
    println!("i18n-add: {} added to {}, {bad} refused, {} left", rows.len(), path.display(), list.len().saturating_sub(rows.len()));
    i32::from(bad > 0)
}

/// таблицы установщика против его строк; тоже по частям, считается процент
fn installer() -> (Vec<String>, String) {
    let (mut problems, need) = installer_needed();
    let need: HashSet<String> = need.into_iter().collect();
    let mut line = vec![];
    for code in PARTIAL {
        let file = format!("installer/lang/{code}.sh");
        let Ok(text) = std::fs::read_to_string(installer_table(code)) else { continue };
        let mut have: HashSet<String> = HashSet::new();
        for r in installer_rows(&text) {
            let (en, tr) = match r {
                Ok(r) => r,
                Err(l) => {
                    problems.push(format!("{file}: not a table row: {l}"));
                    continue;
                }
            };
            if !need.contains(&en) {
                problems.push(format!("{file}: «{en}» is no longer a line of the installer"));
            }
            match installer_bad(code, &en, &tr) {
                "" => {}
                why => problems.push(format!("{file}: {why}: «{en}» → «{tr}»")),
            }
            if !have.insert(en.clone()) {
                problems.push(format!("{file}: duplicate key «{en}»"));
            }
        }
        if !need.is_empty() {
            line.push(format!("{code} {}%", need.iter().filter(|e| have.contains(*e)).count() * 100 / need.len()));
        }
    }
    (problems, if line.is_empty() { String::new() } else { format!("installer {}", line.join(", ")) })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rust_and_tsv_escaping_roundtrip() {
        assert_eq!(unescape_rust(r#"a\"b\\c\nd\te"#), "a\"b\\c\nd\te");
        let raw = "# header\n\n#{:06x}  from\t#{:06x}  из\n  lead \t trail  \nline1\\nline2\ta\\tb\\\\c\n";
        let rows = parse_tsv(raw);
        assert_eq!(rows.len(), 3);
        assert_eq!(rows[0], ("#{:06x}  from".into(), "#{:06x}  из".into()));
        assert_eq!(rows[1], ("  lead ".into(), " trail  ".into()));
        assert_eq!(rows[2], ("line1\nline2".into(), "a\tb\\c".into()));
        let s = "x\\y\nz\tw\"q";
        assert_eq!(unescape_tsv(&escape_tsv(s)), s);
    }
}
