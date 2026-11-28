#[cfg(windows)]
use base64::Engine;

#[cfg(windows)]
use windows::Win32::{
    Graphics::Gdi::{
        CreateCompatibleDC, DeleteDC, DeleteObject, GetDIBits, SelectObject, BITMAPINFO,
        BITMAPINFOHEADER, BI_RGB, DIB_RGB_COLORS, HBITMAP,
    },
    UI::Shell::ExtractIconExW,
    UI::WindowsAndMessaging::{
        DestroyIcon, GetIconInfo, HICON, ICONINFO,
    },
};

#[cfg(windows)]
fn wide(s: &str) -> Vec<u16> {
    use std::ffi::OsStr;
    use std::os::windows::ffi::OsStrExt;
    OsStr::new(s).encode_wide().chain(std::iter::once(0)).collect()
}

/// Extract the first icon from an exe path and return it as a PNG base64 string.
#[cfg(windows)]
pub fn extract_icon_base64(exe_path: &str) -> Option<String> {
    unsafe { extract_icon_base64_inner(exe_path) }
        .or_else(|| appx::logo_base64(std::path::Path::new(exe_path)))
}

/// Packaged (MSIX/Store) apps often ship executables without an embedded icon;
/// their logos are loose PNGs in the package folder, named by the manifest.
#[cfg(windows)]
mod appx {
    use base64::Engine;
    use std::path::{Component, Path, PathBuf};

    const MAX_LOGO_BYTES: u64 = 1024 * 1024;
    /// How far above the exe to look for the package root — games often keep
    /// their executable in a subfolder.
    const MAX_DEPTH: usize = 4;

    pub fn logo_base64(exe: &Path) -> Option<String> {
        let (root, manifest) = exe.ancestors().skip(1).take(MAX_DEPTH).find_map(|dir| {
            let text = std::fs::read_to_string(dir.join("AppxManifest.xml")).ok()?;
            Some((dir.to_path_buf(), text))
        })?;
        let logo = manifest_logo(&manifest)?;
        let file = best_variant(&root.join(logo))?;
        if std::fs::metadata(&file).ok()?.len() > MAX_LOGO_BYTES {
            return None;
        }
        let bytes = std::fs::read(&file).ok()?;
        Some(format!(
            "data:image/png;base64,{}",
            base64::engine::general_purpose::STANDARD.encode(bytes)
        ))
    }

    /// The manifest's logo path, preferring the small square tile (what the
    /// taskbar and Start list show). Paths escaping the package are refused.
    pub fn manifest_logo(xml: &str) -> Option<PathBuf> {
        let attr = |name: &str| {
            let start = xml.find(&format!("{name}=\""))? + name.len() + 2;
            Some(&xml[start..start + xml[start..].find('"')?])
        };
        let element = || {
            let start = xml.find("<Logo>")? + "<Logo>".len();
            Some(&xml[start..start + xml[start..].find('<')?])
        };
        let raw = attr("Square44x44Logo")
            .or_else(|| attr("Square150x150Logo"))
            .or_else(element)?
            .trim();
        let path = PathBuf::from(raw.replace('/', "\\"));
        let safe = !raw.is_empty()
            && path.components().all(|c| matches!(c, Component::Normal(_)))
            && path.extension().is_some_and(|e| e.eq_ignore_ascii_case("png"));
        safe.then_some(path)
    }

    /// Resource qualifiers turn `Logo.png` into files like
    /// `Logo.scale-200.png` or `Logo.altform-unplated_targetsize-256.png`; the
    /// plain name may not exist at all. Picks the largest file — the highest
    /// resolution — skipping high-contrast and light-theme variants.
    pub fn best_variant(logo: &Path) -> Option<PathBuf> {
        let dir = logo.parent()?;
        let stem = logo.file_stem()?.to_str()?.to_lowercase();
        std::fs::read_dir(dir)
            .ok()?
            .flatten()
            .filter_map(|entry| {
                let name = entry.file_name().to_str()?.to_lowercase();
                let qualifiers = name.strip_suffix(".png")?.strip_prefix(&stem)?;
                let ok = qualifiers.is_empty()
                    || (qualifiers.starts_with('.')
                        && !qualifiers.contains("contrast-")
                        && !qualifiers.contains("lightunplated"));
                if !ok {
                    return None;
                }
                let meta = entry.metadata().ok()?;
                meta.is_file().then(|| (meta.len(), entry.path()))
            })
            .max_by_key(|(len, _)| *len)
            .map(|(_, path)| path)
    }
}

/// Linux binaries carry no embedded icon, so the icon has to be looked up
/// indirectly: find the freedesktop `.desktop` entry that launches this
/// executable, then resolve its `Icon=` key against the XDG icon directories.
/// Returns a `data:` URL, or `None` for anything without a desktop entry
/// (Steam/Proton titles, plain binaries) — the UI falls back to its placeholder.
#[cfg(target_os = "linux")]
pub fn lookup_icon_base64(process_name: &str, exe_path: Option<&str>) -> Option<String> {
    let entry = linux::find_desktop_entry(process_name, exe_path)?;
    let icon = linux::desktop_key(&entry, "Icon")?;
    let path = linux::resolve_icon_path(&icon)?;
    linux::encode_icon_file(&path)
}

#[cfg(target_os = "linux")]
mod linux {
    use base64::Engine;
    use std::collections::HashMap;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, Mutex};
    use std::time::{Duration, Instant};

    /// Icon files are inlined into the webview as data URLs, so refuse anything
    /// large enough to bloat the payload — real app icons are a few KB.
    const MAX_ICON_BYTES: u64 = 1024 * 1024;

    /// Preferred icon sizes, best first. `scalable` (SVG) renders sharp at any
    /// size the UI picks, so it leads.
    const ICON_SIZES: [&str; 7] = [
        "scalable", "128x128", "96x96", "64x64", "48x48", "256x256", "32x32",
    ];

    /// XDG base data directories, most specific first, with the Flatpak export
    /// roots appended so Flatpak apps' entries and icons are found too.
    fn data_dirs() -> Vec<PathBuf> {
        let home = std::env::var_os("HOME").map(PathBuf::from);
        let mut dirs = Vec::new();

        if let Some(dir) = std::env::var_os("XDG_DATA_HOME").map(PathBuf::from) {
            dirs.push(dir);
        } else if let Some(home) = &home {
            dirs.push(home.join(".local/share"));
        }

        let system = std::env::var("XDG_DATA_DIRS")
            .unwrap_or_else(|_| "/usr/local/share:/usr/share".to_string());
        dirs.extend(system.split(':').filter(|s| !s.is_empty()).map(PathBuf::from));

        if let Some(home) = &home {
            dirs.push(home.join(".local/share/flatpak/exports/share"));
        }
        dirs.push(PathBuf::from("/var/lib/flatpak/exports/share"));

        dirs.dedup();
        dirs
    }

    /// Reads one key from a desktop entry's `[Desktop Entry]` group. Parsing
    /// stops at the next group header so `[Desktop Action …]` blocks — which
    /// repeat `Exec`/`Icon` for their own alternate launchers — can't be
    /// mistaken for the entry's own values.
    pub fn desktop_key(path: &Path, key: &str) -> Option<String> {
        let content = std::fs::read_to_string(path).ok()?;
        let mut in_entry = false;
        for line in content.lines() {
            let line = line.trim();
            if line.starts_with('[') {
                in_entry = line == "[Desktop Entry]";
                continue;
            }
            if !in_entry {
                continue;
            }
            if let Some(value) = line.strip_prefix(key).and_then(|r| r.strip_prefix('=')) {
                let value = value.trim();
                if !value.is_empty() {
                    return Some(value.to_string());
                }
            }
        }
        None
    }

    /// The executable a desktop entry actually launches. `Exec` values carry
    /// field codes (`%U`, `%f`) and often an `env VAR=… ` prefix, so the first
    /// token that is neither is taken as the program.
    fn exec_program(exec: &str) -> Option<String> {
        for (token, quoted) in exec_tokens(exec) {
            if !quoted && (token == "env" || token.contains('=') || token.starts_with('%')) {
                continue;
            }
            return Path::new(&token)
                .file_name()
                .map(|n| n.to_string_lossy().into_owned());
        }
        None
    }

    /// Splits an `Exec` value into arguments, honouring the desktop entry
    /// spec's double-quoting: a quoted argument may contain spaces, and inside
    /// quotes `\"`, `` \` ``, `\$` and `\\` stand for the literal character.
    /// Each token carries whether any part of it was quoted.
    fn exec_tokens(exec: &str) -> Vec<(String, bool)> {
        let mut tokens = Vec::new();
        let mut current = String::new();
        let mut quoted = false;
        let mut in_quotes = false;
        let mut started = false;
        let mut chars = exec.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => {
                    in_quotes = !in_quotes;
                    quoted = true;
                    started = true;
                }
                '\\' if in_quotes => match chars.next() {
                    Some(n @ ('"' | '`' | '$' | '\\')) => current.push(n),
                    Some(n) => {
                        current.push('\\');
                        current.push(n);
                    }
                    None => current.push('\\'),
                },
                c if c.is_whitespace() && !in_quotes => {
                    if started {
                        tokens.push((std::mem::take(&mut current), quoted));
                    }
                    quoted = false;
                    started = false;
                }
                c => {
                    current.push(c);
                    started = true;
                }
            }
        }
        if started {
            tokens.push((current, quoted));
        }
        tokens
    }

    /// Desktop entries keyed by the executable they launch, plus a weaker index
    /// on the entry's own filename (`steam.desktop` for `steam`, including
    /// reverse-DNS ids like `org.kde.okular`).
    struct DesktopIndex {
        by_exec: HashMap<String, PathBuf>,
        by_stem: HashMap<String, PathBuf>,
    }

    /// Opening the process picker resolves an icon per running process, and
    /// every one of those would otherwise re-read a few hundred desktop files.
    /// Building the index once and reusing it collapses that into a single
    /// scan; the TTL is only there to notice newly installed applications.
    static INDEX: Mutex<Option<(Instant, Arc<DesktopIndex>)>> = Mutex::new(None);
    const INDEX_TTL: Duration = Duration::from_secs(60);

    fn index() -> Arc<DesktopIndex> {
        if let Ok(guard) = INDEX.lock() {
            if let Some((built, cached)) = guard.as_ref() {
                if built.elapsed() < INDEX_TTL {
                    return Arc::clone(cached);
                }
            }
        }

        let mut by_exec = HashMap::new();
        let mut by_stem = HashMap::new();
        // Most specific directory first, and first writer wins, so a user's own
        // entry shadows the system one for the same program.
        for dir in data_dirs() {
            for entry in desktop_files(&dir.join("applications")) {
                for key in ["Exec", "TryExec"] {
                    if let Some(prog) = desktop_key(&entry, key).and_then(|v| exec_program(&v)) {
                        by_exec.entry(prog.to_lowercase()).or_insert(entry.clone());
                    }
                }
                let Some(stem) = entry.file_stem().map(|s| s.to_string_lossy().to_lowercase())
                else {
                    continue;
                };
                if let Some(last) = stem.rsplit('.').next() {
                    by_stem.entry(last.to_string()).or_insert(entry.clone());
                }
                by_stem.entry(stem).or_insert(entry);
            }
        }

        let fresh = Arc::new(DesktopIndex { by_exec, by_stem });
        if let Ok(mut guard) = INDEX.lock() {
            *guard = Some((Instant::now(), Arc::clone(&fresh)));
        }
        fresh
    }

    /// Finds the desktop entry launching `process_name` (or the binary at
    /// `exe_path`). The `Exec` match is authoritative; the entry filename is
    /// only consulted when nothing launches the binary by that name.
    pub fn find_desktop_entry(process_name: &str, exe_path: Option<&str>) -> Option<PathBuf> {
        let mut wanted = vec![process_name.to_lowercase()];
        if let Some(base) = exe_path
            .map(Path::new)
            .and_then(|p| p.file_name())
            .map(|n| n.to_string_lossy().to_lowercase())
        {
            if !wanted.contains(&base) {
                wanted.push(base);
            }
        }

        let index = index();
        wanted
            .iter()
            .find_map(|w| index.by_exec.get(w))
            .or_else(|| wanted.iter().find_map(|w| index.by_stem.get(w)))
            .cloned()
    }

    /// Desktop entries in `dir`, including one level of subdirectories (some
    /// distros group entries into `applications/kde4/` and similar).
    fn desktop_files(dir: &Path) -> Vec<PathBuf> {
        let mut files = Vec::new();
        let Ok(entries) = std::fs::read_dir(dir) else {
            return files;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.extension().is_some_and(|e| e == "desktop") {
                files.push(path);
            } else if path.is_dir() {
                if let Ok(nested) = std::fs::read_dir(&path) {
                    files.extend(
                        nested
                            .flatten()
                            .map(|e| e.path())
                            .filter(|p| p.extension().is_some_and(|e| e == "desktop")),
                    );
                }
            }
        }
        files
    }

    /// Resolves an `Icon=` value — either an absolute path or a themed icon
    /// name — to a file on disk. Themes are searched with `hicolor` (the
    /// freedesktop fallback theme every app installs into) first, then
    /// `pixmaps` for older apps that never adopted the theme layout.
    pub fn resolve_icon_path(icon: &str) -> Option<PathBuf> {
        if icon.starts_with('/') {
            let path = PathBuf::from(icon);
            return path.is_file().then_some(path);
        }

        for dir in data_dirs() {
            let icons = dir.join("icons");
            let mut themes = vec![icons.join("hicolor")];
            if let Ok(entries) = std::fs::read_dir(&icons) {
                themes.extend(
                    entries
                        .flatten()
                        .map(|e| e.path())
                        .filter(|p| p.is_dir() && !p.ends_with("hicolor")),
                );
            }
            for theme in themes {
                for size in ICON_SIZES {
                    for ext in ["svg", "png"] {
                        let candidate = theme.join(size).join("apps").join(format!("{icon}.{ext}"));
                        if candidate.is_file() {
                            return Some(candidate);
                        }
                    }
                }
            }
            for ext in ["png", "svg"] {
                let candidate = dir.join("pixmaps").join(format!("{icon}.{ext}"));
                if candidate.is_file() {
                    return Some(candidate);
                }
            }
        }
        None
    }

    /// Reads an icon file into a `data:` URL. XPM and anything else the webview
    /// can't render is rejected rather than shipped as a broken `<img>`.
    pub fn encode_icon_file(path: &Path) -> Option<String> {
        let mime = match path.extension()?.to_string_lossy().to_lowercase().as_str() {
            "png" => "image/png",
            "svg" => "image/svg+xml",
            "jpg" | "jpeg" => "image/jpeg",
            _ => return None,
        };
        if std::fs::metadata(path).ok()?.len() > MAX_ICON_BYTES {
            return None;
        }
        let bytes = std::fs::read(path).ok()?;
        Some(format!(
            "data:{mime};base64,{}",
            base64::engine::general_purpose::STANDARD.encode(&bytes)
        ))
    }

    #[cfg(test)]
    mod tests {
        use super::*;

        /// Fresh scratch directory per test, removed on drop.
        struct TempDir(PathBuf);
        impl TempDir {
            fn new(tag: &str) -> Self {
                let p = std::env::temp_dir()
                    .join(format!("ihz-icon-{tag}-{}", std::process::id()));
                let _ = std::fs::remove_dir_all(&p);
                std::fs::create_dir_all(&p).unwrap();
                Self(p)
            }
            fn write(&self, name: &str, content: &[u8]) -> PathBuf {
                let p = self.0.join(name);
                std::fs::write(&p, content).unwrap();
                p
            }
        }
        impl Drop for TempDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }

        #[test]
        fn exec_program_skips_env_and_field_codes() {
            assert_eq!(exec_program("/usr/bin/steam %U").as_deref(), Some("steam"));
            assert_eq!(
                exec_program("env GDK_BACKEND=x11 FOO=1 /opt/app/bin/app --flag %f").as_deref(),
                Some("app")
            );
            assert_eq!(exec_program(r#""/opt/game/run.sh" %u"#).as_deref(), Some("run.sh"));
            assert_eq!(exec_program(r#""/opt/My App/run" %u"#).as_deref(), Some("run"));
            assert_eq!(
                exec_program(r#"env A=1 "/opt/My Games/the game" --x"#).as_deref(),
                Some("the game")
            );
            // Escapes inside quotes per the desktop entry spec.
            assert_eq!(
                exec_program(r#""/opt/say \"hi\"/bin\\x" %f"#).as_deref(),
                Some(r"bin\x")
            );
            // A quoted path containing "=" is a program, not an env assignment.
            assert_eq!(exec_program(r#""/opt/a=b/game""#).as_deref(), Some("game"));
            assert_eq!(exec_program("firefox").as_deref(), Some("firefox"));
            assert_eq!(exec_program("env %U"), None);
            assert_eq!(exec_program(""), None);
        }

        #[test]
        fn desktop_key_reads_only_the_main_group() {
            let dir = TempDir::new("key");
            let f = dir.write(
                "app.desktop",
                b"# comment\n\
                  [Desktop Entry]\n\
                  Name=Game\n\
                  IconTheme=ignored\n\
                  Icon = \n\
                  Icon=game-icon\n\
                  Exec=/usr/bin/game %U\n\
                  \n\
                  [Desktop Action new-window]\n\
                  Exec=/usr/bin/other\n\
                  TryExec=/usr/bin/other\n",
            );
            assert_eq!(desktop_key(&f, "Icon").as_deref(), Some("game-icon"));
            assert_eq!(desktop_key(&f, "Exec").as_deref(), Some("/usr/bin/game %U"));
            // Only present in an action group.
            assert_eq!(desktop_key(&f, "TryExec"), None);
            assert_eq!(desktop_key(&f, "Missing"), None);
            assert_eq!(desktop_key(&dir.0.join("nope.desktop"), "Icon"), None);
        }

        #[test]
        fn desktop_key_ignores_keys_before_the_group() {
            let dir = TempDir::new("pre");
            let f = dir.write("a.desktop", b"Icon=early\n[Other]\nIcon=other\n");
            assert_eq!(desktop_key(&f, "Icon"), None);
        }

        #[test]
        fn desktop_files_include_one_nested_level() {
            let dir = TempDir::new("files");
            dir.write("a.desktop", b"");
            dir.write("readme.txt", b"");
            std::fs::create_dir_all(dir.0.join("kde4/deeper")).unwrap();
            dir.write("kde4/b.desktop", b"");
            dir.write("kde4/deeper/c.desktop", b"");
            let mut names: Vec<String> = desktop_files(&dir.0)
                .iter()
                .map(|p| p.file_name().unwrap().to_string_lossy().into_owned())
                .collect();
            names.sort();
            assert_eq!(names, ["a.desktop", "b.desktop"]);
            assert!(desktop_files(&dir.0.join("missing")).is_empty());
        }

        #[test]
        fn absolute_icon_paths_must_exist() {
            let dir = TempDir::new("abs");
            let f = dir.write("icon.png", b"x");
            assert_eq!(resolve_icon_path(f.to_str().unwrap()), Some(f.clone()));
            assert_eq!(resolve_icon_path(dir.0.join("gone.png").to_str().unwrap()), None);
            // A directory is not an icon.
            assert_eq!(resolve_icon_path(dir.0.to_str().unwrap()), None);
        }

        #[test]
        fn encode_icon_file_picks_mime_and_rejects_the_rest() {
            let dir = TempDir::new("enc");
            let png = dir.write("a.PNG", b"abc");
            assert_eq!(encode_icon_file(&png).as_deref(), Some("data:image/png;base64,YWJj"));
            let svg = dir.write("a.svg", b"<svg/>");
            assert!(encode_icon_file(&svg).unwrap().starts_with("data:image/svg+xml;base64,"));
            let jpg = dir.write("a.jpeg", b"");
            assert_eq!(encode_icon_file(&jpg).as_deref(), Some("data:image/jpeg;base64,"));

            assert_eq!(encode_icon_file(&dir.write("a.xpm", b"x")), None);
            assert_eq!(encode_icon_file(&dir.write("noext", b"x")), None);
            assert_eq!(encode_icon_file(&dir.0.join("missing.png")), None);

            let big = dir.write("big.png", &vec![0u8; MAX_ICON_BYTES as usize + 1]);
            assert_eq!(encode_icon_file(&big), None);
            let edge = dir.write("edge.png", &vec![0u8; MAX_ICON_BYTES as usize]);
            assert!(encode_icon_file(&edge).is_some());
        }
    }
}

#[cfg(windows)]
unsafe fn extract_icon_base64_inner(exe_path: &str) -> Option<String> {
    let path_wide = wide(exe_path);
    let mut large: HICON = HICON::default();
    let mut small: HICON = HICON::default();

    let count = ExtractIconExW(
        windows::core::PCWSTR(path_wide.as_ptr()),
        0,
        Some(&mut large),
        Some(&mut small),
        1,
    );
    if count == 0 {
        return None;
    }

    let icon = if !large.is_invalid() { large } else { small };
    if icon.is_invalid() {
        return None;
    }

    let result = icon_to_png_base64(icon);

    if !large.is_invalid() { let _ = DestroyIcon(large); }
    if !small.is_invalid() { let _ = DestroyIcon(small); }

    result
}

#[cfg(windows)]
unsafe fn icon_to_png_base64(icon: HICON) -> Option<String> {
    let mut info = ICONINFO::default();
    GetIconInfo(icon, &mut info).ok()?;

    let hbm_color = HBITMAP(info.hbmColor.0);
    let hbm_mask = HBITMAP(info.hbmMask.0);

    let hdc = CreateCompatibleDC(None);
    let old = SelectObject(hdc, hbm_color);

    let mut bmi = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: std::mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: 32,
            biHeight: -32, // top-down
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            biSizeImage: 0,
            biXPelsPerMeter: 0,
            biYPelsPerMeter: 0,
            biClrUsed: 0,
            biClrImportant: 0,
        },
        bmiColors: [Default::default()],
    };

    let mut pixels = vec![0u8; 32 * 32 * 4];
    let lines = GetDIBits(
        hdc,
        hbm_color,
        0,
        32,
        Some(pixels.as_mut_ptr() as *mut _),
        &mut bmi,
        DIB_RGB_COLORS,
    );

    SelectObject(hdc, old);
    let _ = DeleteDC(hdc);
    let _ = DeleteObject(hbm_color);
    let _ = DeleteObject(hbm_mask);

    if lines == 0 {
        return None;
    }

    // Windows returns BGRA, convert to RGBA
    for chunk in pixels.chunks_mut(4) {
        chunk.swap(0, 2);
    }

    // Encode as PNG using a simple approach via image crate — but we don't have it.
    // Instead, encode as raw RGBA and wrap in a minimal PNG manually.
    let png_bytes = encode_rgba_as_png(&pixels, 32, 32);
    Some(format!(
        "data:image/png;base64,{}",
        base64::engine::general_purpose::STANDARD.encode(&png_bytes)
    ))
}

/// Minimal PNG encoder for RGBA 32x32 images (no external crate needed).
#[cfg(windows)]
fn encode_rgba_as_png(rgba: &[u8], width: u32, height: u32) -> Vec<u8> {

    fn adler32(data: &[u8]) -> u32 {
        let mut s1: u32 = 1;
        let mut s2: u32 = 0;
        for &b in data {
            s1 = (s1 + b as u32) % 65521;
            s2 = (s2 + s1) % 65521;
        }
        (s2 << 16) | s1
    }

    fn crc32(data: &[u8]) -> u32 {
        let mut crc: u32 = 0xFFFF_FFFF;
        for &b in data {
            let mut v = crc ^ (b as u32);
            for _ in 0..8 {
                if v & 1 != 0 { v = (v >> 1) ^ 0xEDB8_8320; } else { v >>= 1; }
            }
            crc = v;
        }
        crc ^ 0xFFFF_FFFF
    }

    fn write_chunk(out: &mut Vec<u8>, tag: &[u8; 4], data: &[u8]) {
        out.extend_from_slice(&(data.len() as u32).to_be_bytes());
        out.extend_from_slice(tag);
        out.extend_from_slice(data);
        let mut crc_data = Vec::with_capacity(4 + data.len());
        crc_data.extend_from_slice(tag);
        crc_data.extend_from_slice(data);
        out.extend_from_slice(&crc32(&crc_data).to_be_bytes());
    }

    let mut out = Vec::new();
    // PNG signature
    out.extend_from_slice(b"\x89PNG\r\n\x1a\n");

    // IHDR
    let mut ihdr = Vec::new();
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.push(8);  // bit depth
    ihdr.push(6);  // color type: RGBA
    ihdr.push(0);  // compression
    ihdr.push(0);  // filter
    ihdr.push(0);  // interlace
    write_chunk(&mut out, b"IHDR", &ihdr);

    // Build raw scanlines with filter byte 0
    let mut raw = Vec::with_capacity((width * 4 + 1) as usize * height as usize);
    for row in 0..height as usize {
        raw.push(0); // filter type None
        raw.extend_from_slice(&rgba[row * width as usize * 4..(row + 1) * width as usize * 4]);
    }

    // Deflate (uncompressed blocks, max 65535 bytes per block)
    let mut deflated = Vec::new();
    deflated.push(0x78); // zlib CMF
    deflated.push(0x01); // zlib FLG (no dict, check bits)
    let chunks = raw.chunks(65535);
    let total = chunks.len();
    for (i, chunk) in raw.chunks(65535).enumerate() {
        let last = i == total - 1;
        deflated.push(if last { 1 } else { 0 });
        let len = chunk.len() as u16;
        deflated.extend_from_slice(&len.to_le_bytes());
        deflated.extend_from_slice(&(!len).to_le_bytes());
        deflated.extend_from_slice(chunk);
    }
    let checksum = adler32(&raw);
    deflated.extend_from_slice(&checksum.to_be_bytes());

    write_chunk(&mut out, b"IDAT", &deflated);
    write_chunk(&mut out, b"IEND", b"");
    out
}



#[cfg(all(test, windows))]
mod tests {
    use super::*;

    /// Splits a PNG into (tag, data, crc) chunks after checking the signature.
    fn chunks(png: &[u8]) -> Vec<([u8; 4], Vec<u8>, u32)> {
        assert_eq!(&png[..8], b"\x89PNG\r\n\x1a\n");
        let mut out = Vec::new();
        let mut i = 8;
        while i < png.len() {
            let len = u32::from_be_bytes(png[i..i + 4].try_into().unwrap()) as usize;
            let tag: [u8; 4] = png[i + 4..i + 8].try_into().unwrap();
            let data = png[i + 8..i + 8 + len].to_vec();
            let crc = u32::from_be_bytes(png[i + 8 + len..i + 12 + len].try_into().unwrap());
            out.push((tag, data, crc));
            i += 12 + len;
        }
        assert_eq!(i, png.len());
        out
    }

    /// Reference CRC-32 (IEEE), independent of the encoder's implementation.
    fn crc32(tag: &[u8], data: &[u8]) -> u32 {
        let mut crc = !0u32;
        for &b in tag.iter().chain(data) {
            crc ^= b as u32;
            for _ in 0..8 {
                crc = if crc & 1 != 0 { (crc >> 1) ^ 0xEDB8_8320 } else { crc >> 1 };
            }
        }
        !crc
    }

    /// Inflates a zlib stream made only of stored (uncompressed) blocks.
    fn inflate_stored(z: &[u8]) -> (Vec<u8>, u32) {
        assert_eq!((z[0] as u16 * 256 + z[1] as u16) % 31, 0, "zlib header check");
        let mut out = Vec::new();
        let mut i = 2;
        loop {
            let last = z[i] & 1 == 1;
            assert_eq!(z[i] >> 1, 0, "only stored blocks expected");
            let len = u16::from_le_bytes([z[i + 1], z[i + 2]]);
            let nlen = u16::from_le_bytes([z[i + 3], z[i + 4]]);
            assert_eq!(len, !nlen);
            out.extend_from_slice(&z[i + 5..i + 5 + len as usize]);
            i += 5 + len as usize;
            if last {
                break;
            }
        }
        let adler = u32::from_be_bytes(z[i..i + 4].try_into().unwrap());
        assert_eq!(i + 4, z.len());
        (out, adler)
    }

    fn png_for(width: u32, height: u32) -> (Vec<u8>, Vec<u8>) {
        let rgba: Vec<u8> = (0..width * height * 4).map(|i| (i % 251) as u8).collect();
        (encode_rgba_as_png(&rgba, width, height), rgba)
    }

    #[test]
    fn png_has_valid_chunks_and_header() {
        let (png, _) = png_for(32, 32);
        let c = chunks(&png);
        let tags: Vec<&[u8; 4]> = c.iter().map(|(t, _, _)| t).collect();
        assert_eq!(tags, vec![b"IHDR", b"IDAT", b"IEND"]);

        for (tag, data, crc) in &c {
            assert_eq!(*crc, crc32(tag, data), "bad CRC in {:?}", std::str::from_utf8(tag));
        }
        // Well-known constant: CRC of an empty IEND chunk.
        assert_eq!(c[2].2, 0xAE42_6082);

        let ihdr = &c[0].1;
        assert_eq!(u32::from_be_bytes(ihdr[0..4].try_into().unwrap()), 32);
        assert_eq!(u32::from_be_bytes(ihdr[4..8].try_into().unwrap()), 32);
        assert_eq!(&ihdr[8..], &[8, 6, 0, 0, 0]);
    }

    #[test]
    fn idat_decodes_back_to_the_input_pixels() {
        let (png, rgba) = png_for(32, 32);
        let idat = &chunks(&png)[1].1;
        let (raw, adler) = inflate_stored(idat);

        // One filter byte (0 = None) in front of every scanline.
        let stride = 32 * 4;
        assert_eq!(raw.len(), 32 * (stride + 1));
        let mut pixels = Vec::new();
        for line in raw.chunks(stride + 1) {
            assert_eq!(line[0], 0);
            pixels.extend_from_slice(&line[1..]);
        }
        assert_eq!(pixels, rgba);

        // Reference Adler-32.
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + x as u32) % 65521;
            b = (b + a) % 65521;
        }
        assert_eq!(adler, (b << 16) | a);
    }

    #[test]
    fn manifest_logo_prefers_small_tile_and_refuses_escapes() {
        use appx::manifest_logo;
        let xml = r#"<Logo>Store.png</Logo><uap:VisualElements Square150x150Logo="Big.png" Square44x44Logo="Assets/Small.png"/>"#;
        assert_eq!(manifest_logo(xml), Some(PathBuf::from("Assets\\Small.png")));
        assert_eq!(
            manifest_logo(r#"<Logo>Store.png</Logo> Square150x150Logo="Big.png""#),
            Some(PathBuf::from("Big.png"))
        );
        assert_eq!(manifest_logo("<Logo> Store.png </Logo>"), Some(PathBuf::from("Store.png")));
        assert_eq!(manifest_logo(r#"Square44x44Logo="..\x.png""#), None);
        assert_eq!(manifest_logo(r#"Square44x44Logo="C:\x.png""#), None);
        assert_eq!(manifest_logo(r#"Square44x44Logo="x.exe""#), None);
        assert_eq!(manifest_logo("<Package/>"), None);
    }

    #[test]
    fn best_variant_takes_largest_non_contrast_file() {
        let dir = std::env::temp_dir().join(format!("ihz-appx-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let write = |name: &str, len: usize| std::fs::write(dir.join(name), vec![0u8; len]).unwrap();
        write("Small.png", 10);
        write("Small.scale-200.png", 20);
        write("Small.altform-unplated_targetsize-256.png", 30);
        write("Small.contrast-black.png", 99);
        write("Small.altform-lightunplated.png", 99);
        write("SmallerThing.png", 99);
        let best = appx::best_variant(&dir.join("Small.png"));
        std::fs::remove_dir_all(&dir).unwrap();
        assert_eq!(
            best.unwrap().file_name().unwrap(),
            "Small.altform-unplated_targetsize-256.png"
        );
    }

    use std::path::PathBuf;

    #[test]
    fn large_images_split_into_multiple_stored_blocks() {
        // 128x128 RGBA = 65,664 raw bytes, just over one 65,535-byte block.
        let (png, rgba) = png_for(128, 128);
        let (raw, _) = inflate_stored(&chunks(&png)[1].1);
        let pixels: Vec<u8> = raw.chunks(128 * 4 + 1).flat_map(|l| l[1..].to_vec()).collect();
        assert_eq!(pixels, rgba);
    }
}
