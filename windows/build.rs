fn main() {
    // 发出 rerun-if-changed 后 Cargo 不再自动监视包内其它文件，必须显式列出
    // build.rs 读取的全部输入（图标与语言目录）。根目录 icon.png 由 tray.rs
    // 直接 include_bytes! 嵌入，Cargo 会按源码依赖自动追踪，不在此处处理。
    println!("cargo:rerun-if-changed=build.rs");
    println!("cargo:rerun-if-changed=icon.png");
    println!("cargo:rerun-if-changed=lang");

    // 动态查找 Windows Kits rc.exe 路径
    if let Some(kits_bin) = find_rc_path() {
        let current_path = std::env::var("PATH").unwrap_or_default();
        // SAFETY: 构建脚本单线程执行，此处改 PATH 无人并发读取。
        unsafe { std::env::set_var("PATH", format!("{};{}", kits_bin, current_path)) };
    }

    let out_dir = std::env::var("OUT_DIR").expect("OUT_DIR 未设置");
    let out_dir = std::path::Path::new(&out_dir);
    let ico_path = out_dir.join("icon.ico");
    let png_path = std::path::Path::new("icon.png");

    // PNG -> ICO (256x256) -> 嵌入 EXE 资源。
    // docs/BUILD.md 声明缺图标会导致构建失败：这里不能再静默吞掉错误，
    // 否则构建成功但 EXE 没有图标，问题直到用户安装后才发现。
    if !png_path.exists() {
        build_fail("缺少 windows/icon.png：无法生成 EXE 资源图标");
    }
    let img = image::open(png_path)
        .unwrap_or_else(|e| build_fail(&format!("解码 windows/icon.png 失败: {e}")));
    let resized = img.resize_exact(256, 256, image::imageops::FilterType::Lanczos3);
    resized
        .save(&ico_path)
        .unwrap_or_else(|e| build_fail(&format!("写入 {} 失败: {e}", ico_path.display())));

    let mut res = winres::WindowsResource::new();
    // OUT_DIR 路径在非 UTF-8 环境下 to_str() 为 None；用 lossy 字符串避免 unwrap panic，
    // 真正的失败由 winres::compile() 的错误报告承担。
    let ico_str = ico_path.to_string_lossy().into_owned();
    res.set_icon(&ico_str);
    res.compile()
        .unwrap_or_else(|e| build_fail(&format!("嵌入 EXE 图标资源失败: {e}")));

    generate_embedded_langs();
}

/// 以非零状态中止构建：`cargo:warning` 让日志里有一行可读原因，panic 终止构建。
fn build_fail(message: &str) -> ! {
    println!("cargo:warning={message}");
    panic!("{message}");
}

/// 扫描 lang/*.lang 生成内嵌语言表：新增语言只需放入文件并重新编译，无需改 Rust 代码。
fn generate_embedded_langs() {
    let out_dir = std::path::PathBuf::from(std::env::var("OUT_DIR").unwrap());
    let mut files = Vec::new();
    if let Ok(entries) = std::fs::read_dir("lang") {
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().and_then(|ext| ext.to_str()) == Some("lang") {
                files.push(path);
            }
        }
    }
    files.sort();

    // 语言文件是源码的一部分；缺失时必须在构建期失败，否则 exe 会直接
    // 把 key（如 notice.port_invalid）显示给用户。
    let has_english = files
        .iter()
        .any(|path| path.file_stem().and_then(|stem| stem.to_str()) == Some("en-US"));
    assert!(
        has_english,
        "缺少 lang/en-US.lang：请确认 windows/lang 已随源码提交"
    );

    let mut code = String::from("pub static EMBEDDED_LANGS: &[(&str, &str)] = &[\n");
    for path in &files {
        let code_tag = path
            .file_stem()
            .and_then(|stem| stem.to_str())
            .unwrap_or_default();
        let file_name = path
            .file_name()
            .and_then(|name| name.to_str())
            .unwrap_or_default();
        code.push_str(&format!(
            "    ({code_tag:?}, include_str!(concat!(env!(\"CARGO_MANIFEST_DIR\"), \"/lang/{file_name}\"))),\n"
        ));
    }
    code.push_str("];\n");
    std::fs::write(out_dir.join("embedded_langs.rs"), code).unwrap();
}

/// 自动检测 Windows Kits SDK 路径，查找 rc.exe
fn find_rc_path() -> Option<String> {
    // 1. 优先从环境变量获取（VS 开发者命令行自动设置）
    if let (Ok(sdk_dir), Ok(sdk_ver)) = (
        std::env::var("WindowsSdkDir"),
        std::env::var("WindowsSDKVersion"),
    ) {
        let ver = sdk_ver.trim_end_matches('\\');
        let dir = sdk_dir.trim_end_matches('\\');
        for arch in &["x64", "x86", "arm64"] {
            let path = format!("{}\\bin\\{}\\{}", dir, ver, arch);
            if std::path::Path::new(&format!("{}\\rc.exe", path)).exists() {
                return Some(path);
            }
        }
    }

    // 2. 扫描默认安装目录，取最新版本
    let base_dirs = &[
        r"C:\Program Files (x86)\Windows Kits\10\bin",
        r"C:\Program Files\Windows Kits\10\bin",
    ];
    for base in base_dirs {
        if let Ok(entries) = std::fs::read_dir(base) {
            let mut versions: Vec<String> = entries
                .filter_map(|e| e.ok())
                .filter(|e| e.file_type().map(|t| t.is_dir()).unwrap_or(false))
                .filter_map(|e| e.file_name().to_str().map(|s| s.to_string()))
                .filter(|s| {
                    s.split('.')
                        .next()
                        .is_some_and(|n| n.parse::<u32>().is_ok())
                })
                .collect();
            // 按版本号降序排列，取最新
            versions.sort_by(|a, b| {
                fn parse_ver(v: &str) -> Vec<u32> {
                    v.split('.').filter_map(|n| n.parse().ok()).collect()
                }
                parse_ver(b).cmp(&parse_ver(a))
            });
            for ver in &versions {
                for arch in &["x64", "x86", "arm64"] {
                    let path = format!("{}\\{}\\{}", base, ver, arch);
                    if std::path::Path::new(&format!("{}\\rc.exe", path)).exists() {
                        return Some(path);
                    }
                }
            }
        }
    }

    None
}
