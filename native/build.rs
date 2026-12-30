use std::{
    env,
    fmt::Write,
    fs,
    path::{Path, PathBuf},
};

fn main() {
    napi_build::setup();
    // `cargo check` for another OS (CI, or Linux checking Windows/macOS code) cannot compile
    // C++ without that OS's toolchain; type checking does not need the object files.
    println!("cargo:rerun-if-env-changed=LINTEL_CHECK_ONLY");
    if env::var_os("LINTEL_CHECK_ONLY").is_none() {
        build_yoga();
        if env::var_os("CARGO_FEATURE_RIVE").is_some() {
            build_rive();
        }
    }
    // `cfg(wpe)`: the WPE web views, which Linux has next to WebKitGTK (src/webview.rs).
    println!("cargo:rustc-check-cfg=cfg(wpe)");
    if env::var_os("CARGO_FEATURE_WEBVIEW").is_some()
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("linux")
    {
        println!("cargo:rustc-cfg=wpe");
    }
    // macOS: GStreamer's framework names its libraries `@rpath/<name>`. A release carries them
    // in the bundle (Contents/Frameworks, packaging/gstreamer-runtime.mjs: the addon is in
    // Contents/Resources/app); a development build uses the framework: GSTREAMER_FRAMEWORK (its
    // Versions/1.0, unpacked anywhere, as CI does), else the installed one. A prebuilt addon
    // (LINTEL_PREBUILT) names only the installed one: no path of the build machine.
    println!("cargo:rerun-if-env-changed=GSTREAMER_FRAMEWORK");
    println!("cargo:rerun-if-env-changed=LINTEL_PREBUILT");
    if env::var_os("CARGO_FEATURE_VIDEO").is_some()
        && env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos")
    {
        let installed = "/Library/Frameworks/GStreamer.framework/Versions/1.0".to_string();
        let framework = match env::var("GSTREAMER_FRAMEWORK") {
            Ok(dir) if env::var_os("LINTEL_PREBUILT").is_none() => dir,
            _ => installed,
        };
        for rpath in [
            "@loader_path/../../Frameworks".to_string(),
            format!("{framework}/lib"),
        ] {
            println!("cargo:rustc-link-arg=-Wl,-rpath,{rpath}");
        }
    }
    generate_schema();
    embed_pack_key();
}

/// The pack key slot (pack.rs, design.md §12.5): a marker, a state byte (0: no key, 1: the
/// development key, 2: a release key) and the public key that app packs must be signed with.
/// The slot is empty: packaging/pack-key.mjs writes the app's key into its copy of the addon. A
/// build from source can fill it with LINTEL_PACK_PUBLIC_KEY (64 hex digits).
fn embed_pack_key() {
    println!("cargo:rerun-if-env-changed=LINTEL_PACK_PUBLIC_KEY");
    let hex = env::var("LINTEL_PACK_PUBLIC_KEY").ok();
    let key: Vec<u8> = hex.map_or_else(
        || vec![0; 32],
        |h| {
            let h = h.trim();
            assert!(
                h.len() == 64 && h.bytes().all(|b| b.is_ascii_hexdigit()),
                "pack public key: give 64 hex digits"
            );
            (0..32)
                .map(|i| u8::from_str_radix(&h[i * 2..i * 2 + 2], 16).unwrap())
                .collect()
        },
    );
    let state: u8 = if key.iter().all(|&b| b == 0) { 0 } else { 2 };
    let mut slot = PACK_KEY_MARKER.to_vec();
    slot.push(state);
    slot.extend([0; 7]);
    slot.extend(key);
    let bytes: String = slot.iter().map(|b| format!("{b},")).collect();
    let code = format!(
        "#[used]\nstatic PACK_KEY_SLOT: [u8; {}] = [{bytes}];\n",
        slot.len()
    );
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("pack_key.rs"),
        code,
    )
    .unwrap();
}

/// The marker before the pack key slot; packaging/pack-key.mjs looks for it in the addon file.
const PACK_KEY_MARKER: &[u8; 24] = b"LINTEL:PACK-KEY-SLOT:V1\0";

/// Compile the Yoga sources that ship with react-native, so layout matches mobile RN.
fn build_yoga() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    // YOGA_DIR, else react-native in the nearest node_modules above (Lintel's own, or a
    // workspace root's).
    let root = env::var("YOGA_DIR").map(PathBuf::from).unwrap_or_else(|_| {
        manifest
            .ancestors()
            .map(|dir| dir.join("node_modules/react-native/ReactCommon/yoga"))
            .find(|dir| dir.join("yoga/Yoga.h").exists())
            .unwrap_or_else(|| manifest.join("../node_modules/react-native/ReactCommon/yoga"))
    });
    let src = root.join("yoga");
    assert!(
        src.join("Yoga.h").exists(),
        "Yoga sources not found at {}",
        src.display()
    );
    let mut files = Vec::new();
    collect_cpp(&src, &mut files);
    cc::Build::new()
        .cpp(true)
        .std("c++20")
        .include(&root)
        .files(&files)
        .flag_if_supported("-Wno-unused-parameter")
        .opt_level(2)
        .compile("yoga");
    println!("cargo:rerun-if-changed={}", src.display());
}

fn collect_cpp(dir: &PathBuf, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_cpp(&path, out);
        } else if path.extension().is_some_and(|e| e == "cpp") {
            out.push(path);
        }
    }
}

/// The Rive C++ runtime and its dependencies (rive feature, docs §11.7), from
/// third_party/ (`node scripts/fetch-rive.mjs`) or `RIVE_DIR`, with the settings of
/// rive-runtime's premake build: HarfBuzz and Yoga symbols renamed (Skia has its own HarfBuzz,
/// and the addon has react-native's Yoga), text and layout on, scripting and audio off.
fn build_rive() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    println!("cargo:rerun-if-env-changed=RIVE_DIR");
    let root = env::var("RIVE_DIR")
        .map(PathBuf::from)
        .unwrap_or_else(|_| manifest.join("third_party"));
    let runtime = root.join("rive-runtime");
    assert!(
        runtime.join("include/rive/file.hpp").exists(),
        "Rive sources not found at {}: run `node scripts/fetch-rive.mjs`",
        root.display()
    );
    let (harfbuzz, sheenbidi, yoga) = (
        root.join("harfbuzz"),
        root.join("SheenBidi"),
        root.join("yoga"),
    );
    let deps = runtime.join("dependencies");
    let out = PathBuf::from(env::var("OUT_DIR").unwrap());
    println!("cargo:rerun-if-changed={}", manifest.join("rive").display());
    for pin in ["rive-runtime", "harfbuzz", "SheenBidi", "yoga"] {
        println!(
            "cargo:rerun-if-changed={}",
            root.join(pin).join(".lintel-pin").display()
        );
    }
    let release = env::var("PROFILE").as_deref() == Ok("release");

    // Names rive's Yoga exports that rive_yoga_renames.h misses (YGNodeStyleSetGapPercent
    // clashed with react-native's Yoga, silently: static archives do not report duplicates).
    let renames = fs::read_to_string(deps.join("rive_yoga_renames.h")).unwrap();
    let mut extra =
        String::from("// Generated by build.rs: Yoga names rive_yoga_renames.h misses.\n");
    let mut seen = std::collections::BTreeSet::new();
    let mut headers = Vec::new();
    collect_ext(&yoga.join("yoga"), "h", &mut headers);
    for h in &headers {
        let text = fs::read_to_string(h).unwrap();
        let macros: Vec<&str> = text
            .lines()
            .filter_map(|l| l.trim_start().strip_prefix("#define "))
            .filter_map(|l| l.split(|c: char| !c.is_alphanumeric() && c != '_').next())
            .collect();
        for word in text.split(|c: char| !c.is_alphanumeric() && c != '_') {
            let yg = word.len() > 2
                && word.starts_with("YG")
                && word[2..].starts_with(|c: char| c.is_ascii_uppercase());
            if yg
                && !macros.contains(&word)
                && !renames.contains(&format!("#define {word} "))
                && seen.insert(word.to_string())
            {
                writeln!(extra, "#define {word} rive_{word}").unwrap();
            }
        }
    }
    fs::write(out.join("lintel_rive_yoga_renames.h"), extra).unwrap();

    let force_include = |b: &mut cc::Build, header: &Path| {
        if b.get_compiler().is_like_msvc() {
            b.flag(format!("/FI{}", header.display()));
        } else {
            b.flag("-include").flag(header.display().to_string());
        }
    };
    let base = |cpp: bool| {
        let mut b = cc::Build::new();
        b.cpp(cpp).warnings(false).opt_level(2);
        if cpp {
            b.std("c++17");
        }
        if release {
            b.define("NDEBUG", None);
        }
        b
    };

    // HarfBuzz: the files and defines of rive's premake file, from its part for every platform
    // (before the first `filter(`; the filters hold the Unreal, console and web settings, such as
    // HB_NO_AAT). Its comments are dropped first: one of them names HB_NO_PAINT, which COLR
    // emoji need.
    let lua = fs::read_to_string(deps.join("premake5_harfbuzz.lua")).unwrap();
    let lua: String = lua
        .lines()
        .map(|l| l.split("--").next().unwrap())
        .collect::<Vec<_>>()
        .join("\n");
    let common = lua.split("filter(").next().unwrap();
    let mut hb = base(true);
    hb.include(&deps).include(harfbuzz.join("src"));
    for token in common.split('\'') {
        if let Some(file) = token.strip_prefix("/src/").filter(|f| f.ends_with(".cc")) {
            hb.file(harfbuzz.join("src").join(file));
        } else if (token.starts_with("HB_") || token == "HAVE_OT")
            && token
                .chars()
                .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
        {
            hb.define(token, None);
        }
    }
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("macos") {
        // As rive's filter for macOS: shaping with CoreText for AAT fonts.
        hb.define("HAVE_CORETEXT", None);
        for file in [
            "hb-coretext.cc",
            "hb-coretext-shape.cc",
            "hb-coretext-font.cc",
        ] {
            hb.file(harfbuzz.join("src").join(file));
        }
        println!("cargo:rustc-link-lib=framework=CoreText");
    }
    if hb.get_compiler().is_like_msvc() {
        hb.flag("/bigobj");
    }
    force_include(&mut hb, &deps.join("rive_harfbuzz_renames.h"));
    // `rive` links these three, so they go after it on the linker line, below. GNU ld (the
    // default on aarch64 Linux) only resolves symbols from an archive that come later, and cc
    // prints each library as it compiles it. lld does not care, so x86_64 builds did not fail.
    hb.cargo_metadata(false).compile("rive_harfbuzz");

    let mut sb = base(false);
    sb.define("SB_CONFIG_UNITY", None)
        .include(sheenbidi.join("Headers"))
        .include(sheenbidi.join("Source"))
        .file(sheenbidi.join("Source/SheenBidi.c"))
        .cargo_metadata(false)
        .compile("rive_sheenbidi");

    let yoga_renames = [
        deps.join("rive_yoga_renames.h"),
        out.join("lintel_rive_yoga_renames.h"),
    ];
    let mut yg = base(true);
    // Yoga's grid code uses designated initializers: C++20 (gcc and clang take them in C++17 as
    // an extension, MSVC does not).
    yg.std("c++20").define("YOGA_EXPORT", "").include(&yoga);
    let mut files = Vec::new();
    collect_ext(&yoga.join("yoga"), "cpp", &mut files);
    yg.files(&files);
    for h in &yoga_renames {
        force_include(&mut yg, h);
    }
    yg.cargo_metadata(false).compile("rive_yoga");

    // The runtime without scripting (src/lua), plus our shim.
    let mut rv = base(true);
    rv.define("_RIVE_INTERNAL_", None)
        .define("WITH_RIVE_TEXT", None)
        .define("WITH_RIVE_LAYOUT", None)
        .define("YOGA_EXPORT", "")
        .include(runtime.join("include"))
        .include(&runtime)
        .include(harfbuzz.join("src"))
        .include(sheenbidi.join("Headers"))
        .include(&yoga)
        .include(&deps);
    if env::var("CARGO_CFG_TARGET_OS").as_deref() == Ok("windows") {
        rv.define("_USE_MATH_DEFINES", None);
    }
    let mut files = Vec::new();
    collect_ext(&runtime.join("src"), "cpp", &mut files);
    files.retain(|f| !f.components().any(|c| c.as_os_str() == "lua"));
    files.push(manifest.join("rive/shim.cpp"));
    rv.files(&files);
    force_include(&mut rv, &deps.join("rive_harfbuzz_renames.h"));
    for h in &yoga_renames {
        force_include(&mut rv, h);
    }
    rv.compile("rive");
    for lib in ["rive_yoga", "rive_sheenbidi", "rive_harfbuzz"] {
        println!("cargo:rustc-link-lib=static={lib}");
    }
}

fn collect_ext(dir: &Path, ext: &str, out: &mut Vec<PathBuf>) {
    for entry in fs::read_dir(dir).unwrap() {
        let path = entry.unwrap().path();
        if path.is_dir() {
            collect_ext(&path, ext, out);
        } else if path.extension().is_some_and(|e| e == ext) {
            out.push(path);
        }
    }
}

/// Generate Rust constants from schema/props.json (the JS side reads the same file).
fn generate_schema() {
    let manifest = PathBuf::from(env::var("CARGO_MANIFEST_DIR").unwrap());
    let path = manifest.join("../schema/props.json");
    println!("cargo:rerun-if-changed={}", path.display());
    let text = fs::read_to_string(&path).unwrap();
    let mut out = String::from("// Generated from schema/props.json by build.rs.\n");
    for (key, prefix) in [
        ("ops", "OP_"),
        ("nodeTypes", "NODE_"),
        ("events", "EV_"),
        ("transformKinds", "TK_"),
    ] {
        for (i, name) in string_array(&text, key).iter().enumerate() {
            writeln!(
                out,
                "pub const {prefix}{}: u32 = {};",
                upper_snake(name),
                i + 1
            )
            .unwrap();
        }
    }
    let props = prop_names(&text);
    for (i, name) in props.iter().enumerate() {
        writeln!(out, "pub const P_{}: u32 = {};", upper_snake(name), i + 1).unwrap();
    }
    writeln!(
        out,
        "#[allow(dead_code)]\npub const PROP_NAMES: [&str; {}] = {:?};",
        props.len(),
        props
    )
    .unwrap();
    fs::write(
        PathBuf::from(env::var("OUT_DIR").unwrap()).join("schema.rs"),
        out,
    )
    .unwrap();
}

// A tiny scanner, so build.rs needs no JSON crate. The schema file has a fixed shape.
fn string_array(text: &str, key: &str) -> Vec<String> {
    let start = text.find(&format!("\"{key}\"")).unwrap();
    let open = start + text[start..].find('[').unwrap();
    let close = open + text[open..].find(']').unwrap();
    text[open + 1..close]
        .split(',')
        .map(|s| s.trim().trim_matches('"').to_string())
        .filter(|s| !s.is_empty())
        .collect()
}

fn prop_names(text: &str) -> Vec<String> {
    let start = text.find("\"props\"").unwrap();
    text[start..]
        .split("\"name\":")
        .skip(1)
        .map(|s| s.trim().split('"').nth(1).unwrap().to_string())
        .collect()
}

fn upper_snake(name: &str) -> String {
    if name.chars().all(|c| !c.is_lowercase()) {
        return name.to_string();
    }
    let mut out = String::new();
    for (i, c) in name.chars().enumerate() {
        if c.is_uppercase() && i > 0 {
            out.push('_');
        }
        out.push(c.to_ascii_uppercase());
    }
    out
}
