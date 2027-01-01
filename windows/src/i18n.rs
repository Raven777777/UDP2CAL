//! 编译期内嵌的多语言文案。
//!
//! `build.rs` 扫描 `lang/*.lang` 生成 `EMBEDDED_LANGS`，这里只做解析、查找与
//! 当前语言管理。新增语言只需放入一个 `.lang` 文件并重新编译。

use std::collections::HashMap;
use std::sync::{OnceLock, RwLock};

mod embedded {
    include!(concat!(env!("OUT_DIR"), "/embedded_langs.rs"));
}

struct Lang {
    code: String,
    name: String,
    map: HashMap<String, String>,
}

struct State {
    langs: Vec<Lang>,
    active: usize,
    english: usize,
}

static STATE: OnceLock<RwLock<State>> = OnceLock::new();

fn state() -> &'static RwLock<State> {
    STATE.get_or_init(|| RwLock::new(State::load()))
}

fn read() -> std::sync::RwLockReadGuard<'static, State> {
    state().read().unwrap_or_else(|e| e.into_inner())
}

fn write() -> std::sync::RwLockWriteGuard<'static, State> {
    state().write().unwrap_or_else(|e| e.into_inner())
}

impl State {
    fn load() -> Self {
        let mut langs: Vec<Lang> = embedded::EMBEDDED_LANGS
            .iter()
            .map(|(code, text)| {
                let map = parse(text);
                let name = map
                    .get("language.name")
                    .cloned()
                    .unwrap_or_else(|| (*code).to_string());
                Lang {
                    code: (*code).to_string(),
                    name,
                    map,
                }
            })
            .collect();
        langs.sort_by(|a, b| a.code.cmp(&b.code));
        if langs.is_empty() {
            langs.push(Lang {
                code: "en-US".to_string(),
                name: "English".to_string(),
                map: HashMap::new(),
            });
        }
        let english = langs
            .iter()
            .position(|lang| lang.code == "en-US")
            .unwrap_or(0);
        let mut state = State {
            langs,
            active: english,
            english,
        };
        state.active = state.resolve(&system_tag());
        state
    }

    /// 精确匹配或主语言前缀匹配（zh-CN → zh）。
    fn find(&self, wanted: &str) -> Option<usize> {
        let codes: Vec<&str> = self.langs.iter().map(|lang| lang.code.as_str()).collect();
        match_language_index(&codes, wanted)
    }

    /// 匹配失败时回退英文。
    fn resolve(&self, wanted: &str) -> usize {
        self.find(wanted).unwrap_or(self.english)
    }
}

/// 在可用语言代码表中匹配 `wanted`：
/// 1. 空串不匹配；
/// 2. 优先精确匹配（忽略大小写）；
/// 3. 否则按主语言前缀（`-`/`_` 之前）匹配，如 `zh-CN`、`zh_TW`、`zh` 都命中 `zh`。
fn match_language_index(codes: &[&str], wanted: &str) -> Option<usize> {
    if wanted.is_empty() {
        return None;
    }
    if let Some(index) = codes
        .iter()
        .position(|code| code.eq_ignore_ascii_case(wanted))
    {
        return Some(index);
    }
    let primary = wanted.split(['-', '_']).next().unwrap_or(wanted);
    codes.iter().position(|code| {
        code.split(['-', '_'])
            .next()
            .is_some_and(|prefix| prefix.eq_ignore_ascii_case(primary))
    })
}

/// 解析 `key = value`。值内部允许出现 `=`；`#` / `;` 开头的行是注释。
/// 空 key 或空值条目直接丢弃：空译文不会阻断英文回退，运行时 `t()` 会继续
/// 回退到英文或 key 本身（而不是返回空串）。
fn parse(text: &str) -> HashMap<String, String> {
    text.trim_start_matches('\u{feff}')
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('#') && !line.starts_with(';'))
        .filter_map(|line| line.split_once('='))
        .map(|(key, value)| (key.trim().to_string(), value.trim().to_string()))
        .filter(|(key, value)| !key.is_empty() && !value.is_empty())
        .collect()
}

fn system_tag() -> String {
    #[cfg(windows)]
    {
        use windows::Win32::Globalization::GetUserDefaultLocaleName;
        let mut buffer = [0u16; 85]; // LOCALE_NAME_MAX_LENGTH
        // SAFETY: `buffer` 是可写切片，函数最多写入 `buffer.len()` 个 UTF-16 单元。
        let len = unsafe { GetUserDefaultLocaleName(&mut buffer) };
        if len > 1 {
            return String::from_utf16_lossy(&buffer[..len as usize - 1]);
        }
    }
    "en-US".to_string()
}

/// 可选语言：(代码, 语言自称)，按代码排序。
pub fn available() -> Vec<(String, String)> {
    read()
        .langs
        .iter()
        .map(|lang| (lang.code.clone(), lang.name.clone()))
        .collect()
}

/// 当前生效的语言代码（用于菜单勾选态）。
pub fn active_code() -> String {
    let state = read();
    state.langs[state.active].code.clone()
}

/// 切换语言。空串表示跟随系统；未知代码回退到系统语言，再回退到英文。
pub fn set_active(code: &str) {
    let mut state = write();
    let wanted = if code.is_empty() {
        system_tag()
    } else {
        code.to_string()
    };
    state.active = state
        .find(&wanted)
        .or_else(|| state.find(&system_tag()))
        .unwrap_or(state.english);
}

/// 把配置中的语言码归一为内嵌语言的规范代码（精确或主语言前缀匹配，
/// 忽略大小写，支持 `-`/`_` 分隔）。空白或无法识别的显式代码返回空串
/// （= 跟随系统）。仅用于配置归一；`set_active` 的未知代码回退语义不变。
pub fn normalize_code(code: &str) -> String {
    let trimmed = code.trim();
    if trimmed.is_empty() {
        return String::new();
    }
    let state = read();
    match state.find(trimmed) {
        Some(index) => state.langs[index].code.clone(),
        None => String::new(),
    }
}

/// 测试用：内嵌语言代码列表（不修改全局当前语言）。
#[cfg(test)]
pub(crate) fn embedded_codes() -> Vec<&'static str> {
    embedded::EMBEDDED_LANGS
        .iter()
        .map(|(code, _)| *code)
        .collect()
}

/// 测试用：按语言代码直接查内嵌文案，不修改全局当前语言（避免并行测试竞态）。
#[cfg(test)]
pub(crate) fn text_for(code: &str, key: &str) -> Option<String> {
    embedded::EMBEDDED_LANGS
        .iter()
        .find(|(lang, _)| *lang == code)
        .and_then(|(_, text)| parse(text).get(key).cloned())
}

/// 取当前语言文案：当前语言 → 英文 → key 本身。
pub fn t(key: &str) -> String {
    let state = read();
    if let Some(value) = state.langs[state.active].map.get(key) {
        return value.clone();
    }
    if let Some(value) = state.langs[state.english].map.get(key) {
        return value.clone();
    }
    key.to_string()
}

/// 取文案并替换 `{name}` 占位符。
pub fn tf(key: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    fill(&t(key), args)
}

fn fill(template: &str, args: &[(&str, &dyn std::fmt::Display)]) -> String {
    debug_assert!(
        !missing_arg(template, args),
        "tf 参数缺少模板占位符: {template}"
    );
    let mut out = String::with_capacity(template.len());
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        out.push_str(&rest[..start]);
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else {
            // 未闭合 `{`：原样保留剩余文本。
            out.push_str(&rest[start..]);
            return out;
        };
        let name = &after[..end];
        if let Some((_, value)) = args.iter().find(|(arg, _)| *arg == name) {
            // 参数值直接写入，不再参与模板扫描，避免值里的 `{name}` 被二次替换。
            out.push_str(&value.to_string());
        } else {
            // 未知占位符原样保留。
            out.push('{');
            out.push_str(name);
            out.push('}');
        }
        rest = &after[end + 1..];
    }
    out.push_str(rest);
    out
}

/// 只扫描模板本身，避免把替换值里的 `{GUID}` 之类误判为未替换占位符。
fn missing_arg(template: &str, args: &[(&str, &dyn std::fmt::Display)]) -> bool {
    let mut rest = template;
    while let Some(start) = rest.find('{') {
        let after = &rest[start + 1..];
        let Some(end) = after.find('}') else { break };
        let name = &after[..end];
        if !name.is_empty() && !args.iter().any(|(arg, _)| *arg == name) {
            return true;
        }
        rest = &after[end + 1..];
    }
    false
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 逐行静态校验语言文件：报告重复 key 与空值（`key =`）。
    /// 解析规则与 `parse` 一致（注释/空行忽略，值内允许 `=`）。
    fn lint_lang_text(text: &str) -> Result<HashMap<String, String>, Vec<String>> {
        let mut map = HashMap::new();
        let mut errors = Vec::new();
        for (index, raw_line) in text.trim_start_matches('\u{feff}').lines().enumerate() {
            let line_no = index + 1;
            let line = raw_line.trim();
            if line.is_empty() || line.starts_with('#') || line.starts_with(';') {
                continue;
            }
            let Some((key, value)) = line.split_once('=') else {
                errors.push(format!("第 {line_no} 行缺少 `=`：{line}"));
                continue;
            };
            let key = key.trim();
            let value = value.trim();
            if key.is_empty() {
                errors.push(format!("第 {line_no} 行 key 为空"));
                continue;
            }
            if value.is_empty() {
                errors.push(format!("第 {line_no} 行 key `{key}` 为空值"));
                continue;
            }
            if map.insert(key.to_string(), value.to_string()).is_some() {
                errors.push(format!("第 {line_no} 行重复 key `{key}`"));
            }
        }
        if errors.is_empty() {
            Ok(map)
        } else {
            Err(errors)
        }
    }

    #[test]
    fn lint_reports_duplicate_keys_and_empty_values() {
        let errors = lint_lang_text("a = 1\nb = 2\na = 3\nc =\nd = x\n").unwrap_err();
        assert_eq!(errors.len(), 2, "应恰好报告 2 个错误: {errors:?}");
        assert!(
            errors
                .iter()
                .any(|e| e.contains("第 3 行") && e.contains("重复") && e.contains("`a`")),
            "{errors:?}"
        );
        assert!(
            errors
                .iter()
                .any(|e| e.contains("第 4 行") && e.contains("空值") && e.contains("`c`")),
            "{errors:?}"
        );
        assert!(lint_lang_text("a = 1\nb = x=y\n").is_ok());
    }

    #[test]
    fn embedded_language_files_have_no_duplicate_keys_or_empty_values() {
        let mut failures = Vec::new();
        for (code, text) in embedded::EMBEDDED_LANGS {
            if let Err(errors) = lint_lang_text(text) {
                for error in errors {
                    failures.push(format!("{code}: {error}"));
                }
            }
        }
        assert!(
            failures.is_empty(),
            "内嵌语言文件静态校验失败:\n{}",
            failures.join("\n")
        );
    }

    #[test]
    fn parse_ignores_comments_blank_lines_and_bom() {
        let map = parse("\u{feff}# comment\n\n a = 1 \n; skip\nb = x=y\n");
        assert_eq!(map.get("a").map(String::as_str), Some("1"));
        assert_eq!(map.get("b").map(String::as_str), Some("x=y"));
        assert_eq!(map.len(), 2);
    }

    #[test]
    fn parse_drops_empty_values() {
        let map = parse("a =\nb = x\n");
        assert!(!map.contains_key("a"), "空值条目应被丢弃: {map:?}");
        assert_eq!(map.get("b").map(String::as_str), Some("x"));
        // 空值被丢弃后，运行时 t() 的 `map.get(key)` 得到 None，会继续回退英文/key。
        assert_eq!(map.get("a"), None);
    }

    #[test]
    fn fill_replaces_named_placeholders() {
        let text = fill("{a}-{b}-{a}", &[("a", &1), ("b", &"x")]);
        assert_eq!(text, "1-x-1");
    }

    #[test]
    fn fill_does_not_rescan_substituted_values() {
        assert_eq!(fill("{a}{b}", &[("a", &"{b}"), ("b", &"X")]), "{b}X");
    }

    #[test]
    fn fill_keeps_unclosed_and_empty_name_placeholders() {
        // 未闭合 `{`：保留剩余原文（`missing_arg` 遇到未闭合也提前结束，不触发断言）。
        assert_eq!(fill("{a} tail {b", &[("a", &1)]), "1 tail {b");
        // 空名 `{}` 不触发缺失参数断言，按未知占位符原样保留；
        // 调试构建下带名字的未知占位符会被 `missing_arg` 的 debug_assert 拦截，
        // release 构建下同样走此保留分支。
        assert_eq!(fill("x{}y", &[("a", &1)]), "x{}y");
    }

    #[test]
    fn fill_detects_missing_argument() {
        assert!(missing_arg("{a}", &[("b", &1)]));
        assert!(!missing_arg("{a}", &[("a", &1)]));
    }

    fn placeholders(text: &str) -> std::collections::BTreeSet<String> {
        let mut found = std::collections::BTreeSet::new();
        let mut rest = text;
        while let Some(start) = rest.find('{') {
            let after = &rest[start + 1..];
            let Some(end) = after.find('}') else { break };
            let name = &after[..end];
            if !name.is_empty() && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') {
                found.insert(name.to_string());
            }
            rest = &after[end + 1..];
        }
        found
    }

    #[test]
    fn embedded_languages_share_placeholders() {
        let english = parse(
            embedded::EMBEDDED_LANGS
                .iter()
                .find(|(code, _)| *code == "en-US")
                .expect("缺少 en-US.lang")
                .1,
        );
        for (code, text) in embedded::EMBEDDED_LANGS {
            if *code == "en-US" {
                continue;
            }
            let map = parse(text);
            for (key, en_value) in &english {
                let value = map.get(key).expect("key 集合测试已覆盖缺失");
                assert_eq!(
                    placeholders(en_value),
                    placeholders(value),
                    "{code} 的占位符不一致: {key}"
                );
            }
        }
    }

    /// 语言标签匹配表：精确/大小写/分隔符/主语言前缀/未知/空串。
    #[test]
    fn language_tag_matching_table() {
        let codes = ["en-US", "ja-JP", "zh-CN"];
        let cases: &[(&str, Option<usize>)] = &[
            ("en-US", Some(0)),
            ("en-us", Some(0)),
            ("EN", Some(0)),
            ("en-GB", Some(0)),
            ("ja-JP", Some(1)),
            ("ja", Some(1)),
            ("ja_jp", Some(1)),
            ("zh-CN", Some(2)),
            ("zh-TW", Some(2)),
            ("zh", Some(2)),
            ("zh_CN", Some(2)),
            ("fr-FR", None),
            ("unknown", None),
            ("", None),
        ];
        for (wanted, expected) in cases {
            assert_eq!(
                match_language_index(&codes, wanted),
                *expected,
                "wanted={wanted:?}"
            );
        }
    }

    #[test]
    fn normalize_code_returns_canonical_code_or_empty_follow_system() {
        for (raw, expected) in [
            (" zh-CN ", "zh-CN"),
            ("ZH-cn", "zh-CN"),
            ("zh_CN", "zh-CN"),
            ("zh-TW", "zh-CN"),
            ("ja", "ja-JP"),
            ("en-GB", "en-US"),
            ("fr-FR", ""),
            ("  ", ""),
            ("", ""),
        ] {
            assert_eq!(normalize_code(raw), expected, "raw={raw:?}");
        }
    }

    /// 从源码中提取 `t("key")` / `tf("key")` / `i18n::t("key")` /
    /// `Notice::template("key", ...)` 等字面量 key（允许 key 跨行缩进）。
    fn literal_keys_in_source(source: &str) -> Vec<String> {
        let mut keys = Vec::new();
        // 逐行剔除整行注释，保留行号/换行以便跨行调用
        let filtered: String = source
            .lines()
            .filter(|line| !line.trim_start().starts_with("//"))
            .collect::<Vec<_>>()
            .join("\n");
        let bytes = filtered.as_bytes();
        for (idx, &b) in bytes.iter().enumerate() {
            if b != b'(' {
                continue;
            }
            let mut matched = false;
            for pattern in ["Notice::template", "i18n::tf", "i18n::t", "tf", "t"] {
                let len = pattern.len();
                if idx < len
                    || !filtered.is_char_boundary(idx - len)
                    || &filtered[idx - len..idx] != pattern
                {
                    continue;
                }
                let start = idx - len;
                // 裸 `t(` / `tf(` 前面必须是分隔符，避免误匹配 format!(...) 等标识符结尾
                let boundary_ok = !matches!(pattern, "t" | "tf") || start == 0 || {
                    let prev = bytes[start - 1];
                    !(prev.is_ascii_alphanumeric() || prev == b'_' || prev == b'.' || prev == b':')
                };
                if boundary_ok {
                    matched = true;
                    break;
                }
            }
            if !matched {
                continue;
            }
            let mut quote = idx + 1;
            while quote < bytes.len() && bytes[quote].is_ascii_whitespace() {
                quote += 1;
            }
            if bytes.get(quote) != Some(&b'"') {
                continue;
            }
            let rest = &filtered[quote + 1..];
            let Some(end) = rest.find('"') else { continue };
            let key = &rest[..end];
            if !key.is_empty() && !key.contains('\n') && key.contains('.') {
                keys.push(key.to_string());
            }
        }
        keys
    }

    fn collect_source_keys(dir: &std::path::Path, keys: &mut std::collections::BTreeSet<String>) {
        let Ok(entries) = std::fs::read_dir(dir) else {
            return;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                collect_source_keys(&path, keys);
            } else if path.extension().and_then(|e| e.to_str()) == Some("rs")
                && let Ok(content) = std::fs::read_to_string(&path)
            {
                keys.extend(literal_keys_in_source(&content));
            }
        }
    }

    #[test]
    fn literal_key_scanner_ignores_unrelated_calls() {
        assert_eq!(
            literal_keys_in_source(r#"let s = format!("{}", x);"#),
            Vec::<String>::new()
        );
        assert_eq!(
            literal_keys_in_source(r#"output("x")"#),
            Vec::<String>::new()
        );
        let commented = format!("// {}(\"ignored.key\")", "t");
        assert_eq!(literal_keys_in_source(&commented), Vec::<String>::new());
        assert_eq!(
            literal_keys_in_source(r#"let a = t("status.stopped");"#),
            vec!["status.stopped".to_string()]
        );
        assert_eq!(
            literal_keys_in_source(r#"i18n::tf("notice.port_reserved", args)"#),
            vec!["notice.port_reserved".to_string()]
        );
        assert_eq!(
            literal_keys_in_source(
                "let n = Notice::template(\n    \"notice.firewall_failed\",\n    level,\n    args,\n);"
            ),
            vec!["notice.firewall_failed".to_string()]
        );
    }

    /// 源码中所有字面量 i18n key 必须在每个内嵌语言里存在（拼错不会退化成
    /// 静默显示 raw key）。
    #[test]
    fn all_source_i18n_keys_exist_in_every_language() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut keys = std::collections::BTreeSet::new();
        collect_source_keys(&src, &mut keys);
        assert!(
            keys.contains("app.tagline"),
            "扫描结果缺少已知 key: {keys:?}"
        );
        assert!(keys.contains("notice.firewall_failed"));
        assert!(keys.len() >= 20, "扫描到的 key 数量异常: {keys:?}");
        // net.rs 使用动态变量 `i18n::t(key)`，其取值来自这三个字面量：
        for key in [
            "engine.decoder_failed",
            "engine.device_failed",
            "engine.audio_timeout",
        ] {
            keys.insert(key.to_string());
        }
        for (code, text) in embedded::EMBEDDED_LANGS {
            let map = parse(text);
            for key in &keys {
                assert!(map.contains_key(key), "{code} 缺少源码引用的 key: {key}");
            }
        }
    }

    /// 反向检查：每个内嵌语言里的所有 key 都必须被源码引用，防止再次残留死 key。
    #[test]
    fn every_language_key_is_referenced_in_source() {
        let src = std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("src");
        let mut referenced = std::collections::BTreeSet::new();
        collect_source_keys(&src, &mut referenced);
        // 动态 key（net.rs 的 `i18n::t(key)`）与 `State::load` 直接取用的语言名。
        for key in [
            "engine.decoder_failed",
            "engine.device_failed",
            "engine.audio_timeout",
            "language.name",
        ] {
            referenced.insert(key.to_string());
        }
        for (code, text) in embedded::EMBEDDED_LANGS {
            let map = parse(text);
            let unused: Vec<&str> = map
                .keys()
                .filter(|key| !referenced.contains(key.as_str()))
                .map(String::as_str)
                .collect();
            assert!(
                unused.is_empty(),
                "{code} 存在源码未引用的死 key: {unused:?}"
            );
        }
    }

    #[test]
    fn embedded_languages_share_the_same_keys() {
        let english = parse(
            embedded::EMBEDDED_LANGS
                .iter()
                .find(|(code, _)| *code == "en-US")
                .expect("缺少 en-US.lang")
                .1,
        );
        assert!(english.contains_key("language.name"));
        for (code, text) in embedded::EMBEDDED_LANGS {
            if *code == "en-US" {
                continue;
            }
            let map = parse(text);
            for key in english.keys() {
                assert!(map.contains_key(key), "{code} 缺少 key: {key}");
            }
            for key in map.keys() {
                assert!(english.contains_key(key), "{code} 多出 key: {key}");
            }
        }
    }
}
