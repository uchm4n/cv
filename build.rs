fn main() {
    println!("cargo::rerun-if-changed=database/migrations");
    println!("cargo::rerun-if-changed=database/schema");

    #[cfg(feature = "standalone")]
    generate();
}

#[cfg(feature = "standalone")]
fn generate() {
    use sha2::{Digest, Sha256};
    use std::collections::{BTreeSet, VecDeque};
    use std::path::{Component, Path, PathBuf};

    const MISSING: &str = "Run npm run build before building standalone";
    const FONTS: [&str; 20] = [
        "public/fonts/IBMPlexMono-LICENSE.txt",
        "public/fonts/IBMPlexMono-Medium.ttf",
        "public/fonts/IBMPlexMono-Regular.ttf",
        "public/fonts/IBMPlexMono-SemiBold.ttf",
        "public/fonts/InstrumentSans-Bold.ttf",
        "public/fonts/InstrumentSans-LICENSE.txt",
        "public/fonts/InstrumentSans-Medium.ttf",
        "public/fonts/InstrumentSans-Regular.ttf",
        "public/fonts/InstrumentSans-SemiBold.ttf",
        "public/fonts/InstrumentSerif-Italic.ttf",
        "public/fonts/InstrumentSerif-Regular.ttf",
        "public/fonts/InstrumentSerif-LICENSE.txt",
        "public/fonts/Inter-ExtraBold.ttf",
        "public/fonts/Inter-LICENSE.txt",
        "public/fonts/Inter-Medium.ttf",
        "public/fonts/Inter-Regular.ttf",
        "public/fonts/Inter-SemiBold.ttf",
        "public/fonts/Kalam-Bold.ttf",
        "public/fonts/Kalam-LICENSE.txt",
        "public/fonts/Kalam-Regular.ttf",
    ];

    for watched in [
        "build.rs",
        "Cargo.toml",
        "public/build/manifest.json",
        "public/build/assets",
        "public/favicon.ico",
        "public/favicon.svg",
        "public/fonts",
        "resources/css",
        "resources/views",
    ] {
        println!("cargo::rerun-if-changed={watched}");
    }

    let root = PathBuf::from(std::env::var("CARGO_MANIFEST_DIR").expect("CARGO_MANIFEST_DIR"));
    let manifest_path = root.join("public/build/manifest.json");
    if !manifest_path.is_file() {
        panic!("{MISSING}");
    }
    let manifest: serde_json::Value =
        serde_json::from_str(&std::fs::read_to_string(&manifest_path).unwrap_or_else(|_| panic!("{MISSING}")))
            .unwrap_or_else(|error| panic!("invalid public/build/manifest.json: {error}"));
    let entries = manifest
        .as_object()
        .unwrap_or_else(|| panic!("invalid public/build/manifest.json: expected an object"));

    let mut bundle: BTreeSet<String> = view_files(&root).into_iter().collect();
    bundle.extend(FONTS.into_iter().map(str::to_owned));
    bundle.extend(
        [
            "resources/css/cv.css",
            "public/favicon.ico",
            "public/favicon.svg",
            "public/build/manifest.json",
        ]
        .into_iter()
        .map(str::to_owned),
    );

    let mut queue: VecDeque<String> = entries
        .iter()
        .filter(|(_, entry)| {
            entry.get("isEntry").and_then(|value| value.as_bool()) == Some(true)
                || entry.get("isDynamicEntry").and_then(|value| value.as_bool()) == Some(true)
        })
        .map(|(key, _)| key.clone())
        .collect();
    if queue.is_empty() {
        panic!("missing entries in public/build/manifest.json");
    }

    let mut visited: BTreeSet<String> = BTreeSet::new();
    let mut css_files: Vec<String> = Vec::new();
    while let Some(key) = queue.pop_front() {
        if !visited.insert(key.clone()) {
            continue;
        }
        let entry = entries
            .get(&key)
            .unwrap_or_else(|| panic!("missing manifest entry: {key}"));
        let file = entry
            .get("file")
            .and_then(|value| value.as_str())
            .unwrap_or_else(|| panic!("missing entry file for manifest entry: {key}"));
        let file = format!("public/build/{}", normalize(file));
        if file.ends_with(".css") {
            css_files.push(file.clone());
        }
        bundle.insert(file);

        for field in ["imports", "dynamicImports"] {
            if let Some(values) = entry.get(field).and_then(|value| value.as_array()) {
                for value in values {
                    let import = value
                        .as_str()
                        .unwrap_or_else(|| panic!("invalid {field} in manifest entry: {key}"));
                    if !entries.contains_key(import) {
                        panic!("missing manifest entry: {import}");
                    }
                    queue.push_back(import.to_owned());
                }
            }
        }
        for field in ["css", "assets"] {
            if let Some(values) = entry.get(field).and_then(|value| value.as_array()) {
                for value in values {
                    let asset = value
                        .as_str()
                        .unwrap_or_else(|| panic!("invalid {field} in manifest entry: {key}"));
                    let asset = format!("public/build/{}", normalize(asset));
                    if asset.ends_with(".css") {
                        css_files.push(asset.clone());
                    }
                    bundle.insert(asset);
                }
            }
        }
    }

    for css in css_files {
        let text = read_checked(&root, &css);
        let text = String::from_utf8_lossy(&text);
        let dir = Path::new(&css)
            .parent()
            .map(|parent| parent.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        let mut rest = text.as_ref();
        while let Some(start) = rest.find("url(") {
            rest = &rest[start + 4..];
            let Some(end) = rest.find(')') else { break };
            let raw = rest[..end].trim().trim_matches(|c| c == '\'' || c == '"');
            rest = &rest[end + 1..];
            let reference = raw.split(['?', '#']).next().unwrap_or_default();
            if reference.is_empty() || reference.starts_with("data:") || reference.starts_with('#') {
                continue;
            }
            if reference.starts_with("http:")
                || reference.starts_with("https:")
                || reference.starts_with("//")
                || reference.starts_with('\\')
            {
                panic!("external asset reference in {css}: {reference}");
            }
            // Site-absolute URLs resolve against public/ in the bundle.
            let joined = if let Some(site) = reference.strip_prefix('/') {
                format!("public/{}", normalize(site))
            } else if dir.is_empty() {
                normalize(reference)
            } else {
                normalize(&format!("{dir}/{reference}"))
            };
            bundle.insert(joined);
        }
    }

    let mut combined = Sha256::new();
    let mut lines = String::from("pub static ASSETS: &[(&str, &[u8], [u8; 32])] = &[\n");
    for name in &bundle {
        check_extension(name);
        let bytes = read_checked(&root, name);
        let digest = Sha256::digest(&bytes);
        combined.update((name.len() as u64).to_le_bytes());
        combined.update(name.as_bytes());
        combined.update((bytes.len() as u64).to_le_bytes());
        combined.update(&bytes);

        let absolute = root.join(Path::new(name));
        let hash = digest
            .iter()
            .map(|byte| format!("0x{byte:02x}"))
            .collect::<Vec<_>>()
            .join(", ");
        lines.push_str(&format!("    ({name:?}, include_bytes!({absolute:?}), [{hash}]),\n"));
    }
    lines.push_str("];\n");

    let asset_id = combined
        .finalize()
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect::<String>();
    lines.push_str(&format!("pub const ASSET_ID: &str = {asset_id:?};\n"));

    let out_dir = PathBuf::from(std::env::var("OUT_DIR").expect("OUT_DIR"));
    std::fs::write(out_dir.join("standalone_assets.rs"), lines).expect("write standalone_assets.rs");

    fn view_files(root: &Path) -> Vec<String> {
        fn visit(root: &Path, relative: &str, out: &mut Vec<String>) {
            let mut entries: Vec<_> = std::fs::read_dir(root.join(relative))
                .unwrap_or_else(|_| panic!("{MISSING}: {relative}"))
                .map(|entry| entry.unwrap_or_else(|_| panic!("{MISSING}: {relative}")))
                .collect();
            entries.sort_by_key(std::fs::DirEntry::file_name);

            for entry in entries {
                let relative = format!("{relative}/{}", entry.file_name().to_string_lossy());
                if entry.file_type().is_ok_and(|kind| kind.is_dir()) {
                    visit(root, &relative, out);
                } else if relative.ends_with(".html") {
                    out.push(relative);
                }
            }
        }

        let mut views = Vec::new();
        visit(root, "resources/views", &mut views);
        views
    }

    fn normalize(path: &str) -> String {
        if path.is_empty()
            || path.starts_with('/')
            || path.starts_with('\\')
            || path.as_bytes().get(1) == Some(&b':')
            || path.contains('\0')
            || path.contains('\\')
        {
            panic!("invalid asset path: {path}");
        }
        let mut parts: Vec<&str> = Vec::new();
        for component in path.split('/') {
            match component {
                "" | "." => {}
                ".." => panic!("parent path in asset reference: {path}"),
                part => parts.push(part),
            }
        }
        if parts.is_empty() {
            panic!("invalid asset path: {path}");
        }
        parts.join("/")
    }

    fn check_extension(path: &str) {
        let extension = Path::new(path)
            .extension()
            .and_then(|value| value.to_str())
            .map(str::to_ascii_lowercase)
            .unwrap_or_default();
        const ALLOWED: [&str; 17] = [
            "avif", "css", "gif", "html", "ico", "jpeg", "jpg", "js", "json", "otf", "png", "svg", "ttf", "txt",
            "webp", "woff", "woff2",
        ];
        if !ALLOWED.contains(&extension.as_str()) {
            panic!("unrecognized asset extension for {path}: {extension}");
        }
    }

    fn read_checked(root: &Path, relative: &str) -> Vec<u8> {
        let mut cumulative = root.to_path_buf();
        for component in Path::new(relative).components() {
            let Component::Normal(part) = component else {
                panic!("invalid asset path: {relative}");
            };
            cumulative.push(part);
            let metadata = std::fs::symlink_metadata(&cumulative).unwrap_or_else(|_| panic!("{MISSING}: {relative}"));
            if metadata.file_type().is_symlink() {
                panic!("symlinked asset path: {relative}");
            }
        }
        if !cumulative.is_file() {
            panic!("{MISSING}: {relative}");
        }
        std::fs::read(&cumulative).unwrap_or_else(|_| panic!("{MISSING}: {relative}"))
    }
}
