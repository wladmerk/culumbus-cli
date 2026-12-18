//! Update check against GitHub releases (public repository, no token, https only).
//!
//! The daemon checks in the background (setting `update-check`) and publishes the result in `status`;
//! `culumbus update` downloads the package, verifies its sha256 and installs it with the user's sudo.
//! Nothing is ever installed silently. The request carries no user data: a fixed User-Agent only.
use serde_json::{json, Value};
use sha2::{Digest, Sha256};
use std::{
    cmp::Ordering,
    io::{Read, Write},
    sync::Mutex,
    time::Duration,
};

/// Repository the releases (deb, rpm and their .sha256) are published in.
pub const REPO: &str = "wladmerk/culumbus-desktop";
pub const USER_AGENT: &str = "culumbus-update-check";
/// Only these hosts may be contacted, for the API call, the asset links and every redirect.
pub const ALLOWED_HOSTS: &[&str] =
    &["api.github.com", "github.com", "objects.githubusercontent.com", "release-assets.githubusercontent.com"];
const MAX_JSON: u64 = 4 << 20;
const MAX_SHA: u64 = 4096;
const MAX_PKG: u64 = 600 << 20;
const MAX_REDIRECTS: u32 = 5;

/// Version of this build: `CULUMBUS_BUILD_VERSION` at build time (e.g. `0.3.6~dev13`), else the crate version.
pub fn build_version() -> &'static str {
    option_env!("CULUMBUS_BUILD_VERSION").unwrap_or(env!("CARGO_PKG_VERSION"))
}

// ---- versions ----

/// `1.2.3` or `1.2.3~dev4` (also `-dev4`); a `dev` build is older than the same final version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Version {
    nums: Vec<u64>,
    dev: Option<u64>,
}

impl Version {
    pub fn parse(s: &str) -> Result<Version, String> {
        let s = s.strip_prefix('v').unwrap_or(s);
        if s.len() > 32 || !s.chars().all(|c| c.is_ascii_alphanumeric() || ".~+-".contains(c)) {
            return Err(format!("bad version `{}`", s.escape_debug()));
        }
        let (core, dev) = match s.find(['~', '-']) {
            Some(i) => {
                let tail = &s[i + 1..];
                let d = tail.strip_prefix("dev").ok_or_else(|| format!("unsupported version suffix in `{s}`"))?;
                (&s[..i], Some(if d.is_empty() { 0 } else { d.parse::<u64>().map_err(|_| format!("bad dev number in `{s}`"))? }))
            }
            None => (s, None),
        };
        let nums = core
            .split('.')
            .map(|p| p.parse::<u64>().map_err(|_| format!("bad version `{s}`")))
            .collect::<Result<Vec<_>, _>>()?;
        if nums.is_empty() || nums.len() > 4 {
            return Err(format!("bad version `{s}`"));
        }
        Ok(Version { nums, dev })
    }
}

impl Ord for Version {
    fn cmp(&self, o: &Self) -> Ordering {
        let n = self.nums.len().max(o.nums.len());
        for i in 0..n {
            let (a, b) = (self.nums.get(i).copied().unwrap_or(0), o.nums.get(i).copied().unwrap_or(0));
            if a != b {
                return a.cmp(&b);
            }
        }
        match (self.dev, o.dev) {
            (None, None) => Ordering::Equal,
            (Some(_), None) => Ordering::Less,
            (None, Some(_)) => Ordering::Greater,
            (Some(a), Some(b)) => a.cmp(&b),
        }
    }
}
impl PartialOrd for Version {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

// ---- URLs ----

/// `https://host/...` with a host from the allow-list; no userinfo (`@`), no port, no backslashes.
pub fn url_allowed(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else { return false };
    if url.contains('\\') || url.chars().any(|c| c.is_control() || c == ' ') {
        return false;
    }
    let authority = rest.split(['/', '?', '#']).next().unwrap_or("");
    if authority.is_empty() || authority.contains('@') || authority.contains(':') {
        return false;
    }
    ALLOWED_HOSTS.contains(&authority.to_ascii_lowercase().as_str())
}

fn host_of(url: &str) -> &str {
    url.strip_prefix("https://").unwrap_or("").split(['/', '?', '#']).next().unwrap_or("")
}

// ---- release, assets ----

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PkgKind {
    Deb,
    Rpm,
}

/// Package type for this distribution from the text of /etc/os-release (`ID` and `ID_LIKE`).
pub fn pkg_kind(os_release: &str) -> Option<PkgKind> {
    let mut ids: Vec<String> = vec![];
    for line in os_release.lines() {
        let Some((k, v)) = line.split_once('=') else { continue };
        if k == "ID" || k == "ID_LIKE" {
            ids.extend(v.trim().trim_matches(['"', '\'']).split_whitespace().map(|s| s.to_ascii_lowercase()));
        }
    }
    let has = |names: &[&str]| ids.iter().any(|i| names.contains(&i.as_str()));
    if has(&["debian", "ubuntu"]) {
        Some(PkgKind::Deb)
    } else if has(&["fedora", "rhel", "centos", "suse", "opensuse"]) {
        Some(PkgKind::Rpm)
    } else {
        None
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Asset {
    pub name: String,
    pub url: String,
    pub size: u64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Release {
    /// Tag as published (`v0.3.7`).
    pub tag: String,
    pub version: String,
    pub assets: Vec<Asset>,
}

/// Parses the `releases/latest` answer. Draft and pre-release are refused.
pub fn parse_release(body: &str) -> Result<Release, String> {
    let v: Value = serde_json::from_str(body).map_err(|e| format!("bad release JSON: {e}"))?;
    if v["draft"].as_bool() != Some(false) || v["prerelease"].as_bool() != Some(false) {
        return Err("latest release is a draft or pre-release, or the flags are missing".into());
    }
    let tag = v["tag_name"].as_str().ok_or("release has no tag_name")?;
    Version::parse(tag)?; // strict: length, characters, no whitespace
    let assets = v["assets"]
        .as_array()
        .map(|a| {
            a.iter()
                .filter_map(|x| {
                    Some(Asset {
                        name: x["name"].as_str()?.to_string(),
                        url: x["browser_download_url"].as_str()?.to_string(),
                        size: x["size"].as_u64().unwrap_or(0),
                    })
                })
                .collect()
        })
        .unwrap_or_default();
    Ok(Release { tag: tag.to_string(), version: tag.strip_prefix('v').unwrap_or(tag).to_string(), assets })
}

fn safe_name(n: &str) -> bool {
    !n.is_empty() && n.len() < 200 && !n.starts_with('.') && n.chars().all(|c| c.is_ascii_alphanumeric() || "._~+-".contains(c))
}

/// Strict file-name patterns. deb: `culumbus_<ver>_<arch>.deb`; rpm: `culumbus-<ver>-<rel>.<arch>.rpm`.
/// Returns (version, arch) as written in the name.
pub fn parse_pkg_name(name: &str, kind: PkgKind) -> Option<(String, String)> {
    let ok = |t: &str| !t.is_empty() && t.chars().all(|c| c.is_ascii_alphanumeric() || ".~+-".contains(c));
    match kind {
        PkgKind::Deb => {
            let parts: Vec<&str> = name.strip_prefix("culumbus_")?.strip_suffix(".deb")?.split('_').collect();
            (parts.len() == 2 && ok(parts[0]) && ok(parts[1]) && !parts[1].contains('.')).then(|| (parts[0].to_string(), parts[1].to_string()))
        }
        PkgKind::Rpm => {
            let body = name.strip_prefix("culumbus-")?.strip_suffix(".rpm")?;
            let (vr, arch) = body.rsplit_once('.')?;
            let (ver, rel) = vr.split_once('-')?;
            (ok(ver) && ok(rel) && arch.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') && !arch.is_empty()).then(|| (ver.to_string(), arch.to_string()))
        }
    }
}

/// Upstream part of a package version: without the packaging revision (`0.3.7-1` is `0.3.7`).
fn upstream(v: &str) -> &str {
    v.rsplit_once('-').map_or(v, |(a, _)| a)
}

fn arch_tag(kind: PkgKind, arch: &str) -> Option<&'static str> {
    match (kind, arch) {
        (PkgKind::Deb, "x86_64") => Some("amd64"),
        (PkgKind::Deb, "aarch64") => Some("arm64"),
        (PkgKind::Rpm, "x86_64") => Some("x86_64"),
        (PkgKind::Rpm, "aarch64") => Some("aarch64"),
        _ => None,
    }
}

/// Download links must point at OUR repository and this release: either
/// `https://github.com/<REPO>/releases/download/<tag>/<name>` or `https://api.github.com/repos/<REPO>/releases/assets/<id>`.
pub fn asset_url_ok(url: &str, tag: &str, name: &str) -> bool {
    if url == format!("https://github.com/{REPO}/releases/download/{tag}/{name}") {
        return url_allowed(url);
    }
    match url.strip_prefix(&format!("https://api.github.com/repos/{REPO}/releases/assets/")) {
        Some(id) => !id.is_empty() && id.len() < 20 && id.chars().all(|c| c.is_ascii_digit()),
        None => false,
    }
}

/// The package for this system and its `.sha256` asset: only complete pairs, exact names, links into our
/// repository, version of the name equal to the release. `arch` is `std::env::consts::ARCH`.
pub fn pick_asset<'a>(rel: &'a Release, kind: PkgKind, arch: &str) -> Option<(&'a Asset, &'a Asset)> {
    let want_arch = arch_tag(kind, arch)?;
    let rel_v = Version::parse(&rel.version).ok()?;
    rel.assets.iter().find_map(|a| {
        let (ver, a_arch) = parse_pkg_name(&a.name, kind)?;
        let same_ver = Version::parse(upstream(&ver)).ok().map_or(false, |v| v.cmp(&rel_v) == Ordering::Equal);
        if a_arch != want_arch || !same_ver || !safe_name(&a.name) || !asset_url_ok(&a.url, &rel.tag, &a.name) {
            return None;
        }
        let sha_name = format!("{}.sha256", a.name);
        let sha = rel.assets.iter().find(|x| x.name == sha_name && asset_url_ok(&x.url, &rel.tag, &x.name))?;
        Some((a, sha))
    })
}

// ---- package metadata (checked before sudo) ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PkgMeta {
    pub name: String,
    pub version: String,
    pub arch: String,
    /// rpm epoch as printed (`(none)` when absent); empty for deb.
    pub epoch: String,
}

fn meta_token(t: &str) -> bool {
    !t.is_empty() && t.len() <= 64 && t.chars().all(|c| c.is_ascii_alphanumeric() || ".~+-:_".contains(c))
}

/// Output of `dpkg-deb -f <file> Package Version Architecture` (three `Key: value` lines, any order) or
/// `rpm -qp --qf '%{NAME} %{EPOCH} %{VERSION}-%{RELEASE} %{ARCH}\n' <file>` (one line, four fields).
/// Anything else (extra lines, spaces or control characters inside a value) is refused.
pub fn parse_meta(kind: PkgKind, out: &str) -> Result<PkgMeta, String> {
    let bad = || "unexpected package metadata".to_string();
    let body = out.strip_suffix('\n').unwrap_or(out);
    match kind {
        PkgKind::Rpm => {
            let f: Vec<&str> = body.split(' ').collect();
            if f.len() != 4 || !(meta_token(f[0]) && (f[1] == "(none)" || meta_token(f[1])) && meta_token(f[2]) && meta_token(f[3])) {
                return Err(bad());
            }
            Ok(PkgMeta { name: f[0].into(), epoch: f[1].into(), version: f[2].into(), arch: f[3].into() })
        }
        PkgKind::Deb => {
            let (mut n, mut v, mut a) = (None, None, None);
            let mut lines = 0;
            for l in body.split('\n') {
                lines += 1;
                let (k, val) = l.split_once(": ").ok_or_else(bad)?;
                if !meta_token(val) {
                    return Err(bad());
                }
                let slot = match k {
                    "Package" => &mut n,
                    "Version" => &mut v,
                    "Architecture" => &mut a,
                    _ => return Err(bad()),
                };
                if slot.replace(val.to_string()).is_some() {
                    return Err(bad());
                }
            }
            match (lines, n, v, a) {
                (3, Some(name), Some(version), Some(arch)) => Ok(PkgMeta { name, version, arch, epoch: String::new() }),
                _ => Err(bad()),
            }
        }
    }
}

/// The package must be `culumbus`, of this release, for this machine, and STRICTLY newer than `current`.
pub fn check_meta(m: &PkgMeta, kind: PkgKind, rel: &Release, arch: &str, current: &str) -> Result<(), String> {
    if m.name != "culumbus" {
        return Err(format!("package name is `{}`, expected `culumbus`", m.name));
    }
    if kind == PkgKind::Rpm && m.epoch != "(none)" {
        return Err(format!("package has epoch `{}`: refused", m.epoch));
    }
    if Some(m.arch.as_str()) != arch_tag(kind, arch) {
        return Err(format!("package architecture `{}` does not fit this system", m.arch));
    }
    let pv = Version::parse(upstream(&m.version))?;
    if pv.cmp(&Version::parse(&rel.version)?) != Ordering::Equal {
        return Err(format!("package version {} does not match release {}", m.version, rel.version));
    }
    if pv <= Version::parse(current)? {
        return Err(format!("package version {} is not newer than the installed {current} (downgrade refused)", m.version));
    }
    Ok(())
}

/// Runs the metadata tool by its absolute path.
pub fn read_meta(kind: PkgKind, file: &std::path::Path) -> Result<PkgMeta, String> {
    let mut c = match kind {
        PkgKind::Deb => {
            let mut c = std::process::Command::new(exe(&["/usr/bin/dpkg-deb"]).ok_or("/usr/bin/dpkg-deb not found: cannot check the package")?);
            c.arg("-f").arg(file).args(["Package", "Version", "Architecture"]);
            c
        }
        PkgKind::Rpm => {
            let mut c = std::process::Command::new(exe(&["/usr/bin/rpm"]).ok_or("/usr/bin/rpm not found: cannot check the package")?);
            c.args(["-qp", "--qf", "%{NAME} %{EPOCH} %{VERSION}-%{RELEASE} %{ARCH}\\n"]).arg(file);
            c
        }
    };
    let o = c.output().map_err(|e| format!("cannot read package metadata: {e}"))?;
    if !o.status.success() {
        return Err("cannot read package metadata: the file is not a valid package".into());
    }
    parse_meta(kind, &String::from_utf8_lossy(&o.stdout))
}

/// First of the absolute paths that is an executable file.
pub fn exe(candidates: &[&'static str]) -> Option<&'static str> {
    use std::os::unix::fs::PermissionsExt;
    candidates.iter().copied().find(|p| std::fs::metadata(p).map_or(false, |m| m.is_file() && m.permissions().mode() & 0o111 != 0))
}

// ---- checksum ----

/// First token of a `.sha256` file (`<hex>  <name>` or just `<hex>`), lowercased; `None` if not 64 hex digits.
pub fn parse_sha256(text: &str) -> Option<String> {
    let t = text.split_whitespace().next()?.to_ascii_lowercase();
    (t.len() == 64 && t.chars().all(|c| c.is_ascii_hexdigit())).then_some(t)
}

pub fn sha256_of(path: &std::path::Path) -> Result<String, String> {
    let mut f = std::fs::File::open(path).map_err(|e| format!("{}: {e}", path.display()))?;
    let mut h = Sha256::new();
    let mut buf = [0u8; 65536];
    loop {
        let n = f.read(&mut buf).map_err(|e| e.to_string())?;
        if n == 0 {
            break;
        }
        h.update(&buf[..n]);
    }
    Ok(h.finalize().iter().map(|b| format!("{b:02x}")).collect())
}

/// Compares the file with the text of its `.sha256`; any mismatch is an error.
pub fn verify_file(path: &std::path::Path, sha_text: &str) -> Result<(), String> {
    let want = parse_sha256(sha_text).ok_or("the .sha256 file is not a valid checksum")?;
    let got = sha256_of(path)?;
    if got == want {
        Ok(())
    } else {
        Err("sha256 mismatch: the download is damaged or was replaced".into())
    }
}

// ---- network ----

/// What the code needs from the network; tests substitute it.
pub trait Http {
    /// GET `url` (already checked against the allow-list) and write at most `limit` bytes into `out`.
    fn fetch(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String>;
}

/// Network with a total deadline for one `fetch` (all redirects and the body together).
pub struct Net {
    pub deadline: Duration,
}

impl Net {
    /// Release check: 60 s in total.
    pub fn check() -> Net {
        Net { deadline: Duration::from_secs(60) }
    }
    /// Package download: generous but bounded.
    pub fn download() -> Net {
        Net { deadline: Duration::from_secs(30 * 60) }
    }
}

/// The first request may only go to the release API or to a link inside our repository; after a redirect
/// only the two GitHub download hosts are allowed.
pub fn hop_allowed(url: &str, first: bool) -> bool {
    if !url_allowed(url) {
        return false;
    }
    let host = host_of(url).to_ascii_lowercase();
    if first {
        let prefix_dl = format!("https://github.com/{REPO}/releases/download/");
        let prefix_api = format!("https://api.github.com/repos/{REPO}/releases/");
        url.starts_with(&prefix_dl) || url.starts_with(&prefix_api)
    } else {
        host == "objects.githubusercontent.com" || host == "release-assets.githubusercontent.com"
    }
}

fn agent() -> ureq::Agent {
    ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(60))
        .timeout_write(Duration::from_secs(60))
        .max_idle_connections(0)
        .max_idle_connections_per_host(0)
        .redirects(0) // followed by hand, so every hop is checked
        .user_agent(USER_AGENT)
        .build()
}

// Limitation: ureq 2.12 resolves host names synchronously, so DNS is not covered by `deadline`
// (only connect, read and the body are); a hung resolver can delay one check beyond 60 s.
impl Http for Net {
    fn fetch(&self, url: &str, limit: u64, out: &mut dyn Write) -> Result<(), String> {
        let ag = agent();
        let start = std::time::Instant::now();
        let mut cur = url.to_string();
        for hop in 0..=MAX_REDIRECTS {
            if !hop_allowed(&cur, hop == 0) {
                return Err(format!("refusing to contact {}", host_of(&cur)));
            }
            let left = self.deadline.checked_sub(start.elapsed()).filter(|d| !d.is_zero()).ok_or("timed out")?;
            let accept = if host_of(&cur) == "api.github.com" { "application/vnd.github+json" } else { "*/*" };
            let resp = match ag.get(&cur).set("Accept", accept).timeout(left).call() {
                Ok(r) => r,
                Err(ureq::Error::Status(c, _)) => return Err(format!("HTTP {c} from {}", host_of(&cur))),
                Err(e) => return Err(format!("network: {e}")),
            };
            if (300..400).contains(&resp.status()) {
                cur = resp.header("Location").ok_or("redirect without Location")?.to_string();
                continue;
            }
            let mut r = resp.into_reader().take(limit + 1);
            let n = std::io::copy(&mut r, out).map_err(|e| format!("download: {e}"))?;
            if n > limit {
                return Err("download is larger than expected".into());
            }
            return Ok(());
        }
        Err("too many redirects".into())
    }
}

pub fn latest_url() -> String {
    format!("https://api.github.com/repos/{REPO}/releases/latest")
}

pub fn fetch_release(http: &dyn Http) -> Result<Release, String> {
    let mut buf = vec![];
    http.fetch(&latest_url(), MAX_JSON, &mut buf)?;
    parse_release(&String::from_utf8_lossy(&buf))
}

// ---- check result ----

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UpdateInfo {
    pub current: String,
    pub latest: String,
    pub available: bool,
    pub asset: Option<String>,
    pub checked_at: u64,
}

/// The `update` field of `status`: `null` when there is no result, else
/// `{"current","latest","available","asset"(string|null),"checked_at"}`.
pub fn info_json(i: &Option<UpdateInfo>) -> Value {
    match i {
        None => Value::Null,
        Some(i) => json!({
            "current": i.current, "latest": i.latest, "available": i.available,
            "asset": i.asset, "checked_at": i.checked_at,
        }),
    }
}

/// Pure decision: compares the release with `current` and picks the package for this system.
pub fn evaluate(rel: &Release, current: &str, os_release: &str, arch: &str, now: u64) -> Result<UpdateInfo, String> {
    let (cur, new) = (Version::parse(current)?, Version::parse(&rel.version)?);
    let available = new > cur;
    let asset = pkg_kind(os_release).and_then(|k| pick_asset(rel, k, arch)).map(|(p, _)| p.name.clone());
    Ok(UpdateInfo { current: current.to_string(), latest: rel.version.clone(), available, asset, checked_at: now })
}

pub fn now_secs() -> u64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.as_secs()).unwrap_or(0)
}

pub fn read_os_release() -> String {
    std::fs::read_to_string("/etc/os-release").or_else(|_| std::fs::read_to_string("/usr/lib/os-release")).unwrap_or_default()
}

pub fn check_now(http: &dyn Http) -> Result<(UpdateInfo, Release), String> {
    let rel = fetch_release(http)?;
    let info = evaluate(&rel, build_version(), &read_os_release(), std::env::consts::ARCH, now_secs())?;
    Ok((info, rel))
}

// ---- daemon side ----

static STATE: Mutex<Option<UpdateInfo>> = Mutex::new(None);

/// Value for the `update` field of the daemon status.
pub fn status_value() -> Value {
    info_json(&STATE.lock().unwrap_or_else(|e| e.into_inner()))
}

pub const FIRST_DELAY: Duration = Duration::from_secs(60);
pub const TICK: Duration = Duration::from_secs(60);
const EVERY: u64 = 24 * 3600;
const RETRY: u64 = 3600;

/// One wake-up of the background checker. `enabled`: the setting `update-check`; `next_due`: unix time of the
/// next check. Switched off: the result is dropped and the network is not touched. Returns the new `next_due`.
pub fn tick(http: &dyn Http, enabled: &dyn Fn() -> bool, now: u64, next_due: u64, state: &Mutex<Option<UpdateInfo>>) -> u64 {
    let set = |v: Option<UpdateInfo>| *state.lock().unwrap_or_else(|e| e.into_inner()) = v;
    if !enabled() {
        set(None);
        return now; // check right away once it is switched on again
    }
    if now < next_due {
        return next_due;
    }
    match fetch_release(http).and_then(|rel| evaluate(&rel, build_version(), &read_os_release(), std::env::consts::ARCH, now)) {
        Ok(i) => {
            if !enabled() {
                // switched off while the request was running: do not publish
                set(None);
                return now;
            }
            set(Some(i));
            now + EVERY
        }
        Err(e) => {
            eprintln!("update check failed: {e}"); // never shown to the user
            if !enabled() {
                set(None); // switched off during the failed request: drop the published state at once
                return now;
            }
            now + RETRY
        }
    }
}

/// Background thread of the daemon. `enabled` reads the setting each time.
pub fn spawn_checker(enabled: impl Fn() -> bool + Send + 'static) {
    std::thread::spawn(move || {
        std::thread::sleep(FIRST_DELAY);
        let mut next_due = 0;
        loop {
            next_due = tick(&Net::check(), &enabled, now_secs(), next_due, &STATE);
            std::thread::sleep(TICK);
        }
    });
}

// ---- install (CLI) ----

/// Command line that installs the package: `[<sudo>] <apt|dnf> install -y <path>`. `installer` and `sudo` are
/// absolute paths; `sudo` is `None` when already root. The package path must be absolute and not start with `-`.
pub fn install_command(installer: &str, sudo: Option<&str>, path: &std::path::Path) -> Result<Vec<String>, String> {
    let p = path.to_string_lossy().into_owned();
    if !path.is_absolute() || !installer.starts_with('/') || sudo.map_or(false, |x| !x.starts_with('/')) {
        return Err("install paths must be absolute".into());
    }
    let mut v: Vec<String> = sudo.map(String::from).into_iter().collect();
    v.push(installer.to_string());
    v.extend(["install", "-y"].map(String::from));
    v.push(p);
    Ok(v)
}

/// Absolute installer for the package type: `apt` (or `apt-get`) for deb, `dnf` for rpm.
pub fn installer_for(kind: PkgKind) -> Option<&'static str> {
    match kind {
        PkgKind::Deb => exe(&["/usr/bin/apt", "/usr/bin/apt-get"]),
        PkgKind::Rpm => exe(&["/usr/bin/dnf"]),
    }
}

/// Cache directory for downloads: `$XDG_CACHE_HOME` if it is absolute, else `~/.cache`.
pub fn cache_base(xdg: Option<&str>, home: Option<&str>) -> Option<std::path::PathBuf> {
    match xdg {
        Some(x) if std::path::Path::new(x).is_absolute() => Some(x.into()),
        _ => home.filter(|h| std::path::Path::new(h).is_absolute()).map(|h| std::path::Path::new(h).join(".cache")),
    }
}

/// Private (0700) temporary directory, removed on drop whatever the outcome. A Ctrl-C kills the process
/// without running `drop`, so [`remove_stale`] clears leftovers on the next run.
pub struct TempDir(pub std::path::PathBuf);

const DIR_PREFIX: &str = "culumbus-update-";

impl TempDir {
    pub fn create_in(base: &std::path::Path) -> Result<TempDir, String> {
        use std::os::unix::fs::DirBuilderExt;
        std::fs::create_dir_all(base).map_err(|e| format!("{}: {e}", base.display()))?;
        let base = std::fs::canonicalize(base).map_err(|e| format!("{}: {e}", base.display()))?;
        let nanos = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map(|d| d.subsec_nanos()).unwrap_or(0);
        let dir = base.join(format!("{DIR_PREFIX}{}-{nanos}", std::process::id()));
        std::fs::DirBuilder::new().mode(0o700).create(&dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        Ok(TempDir(dir))
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

/// Removes `culumbus-update-*` directories in `base` not touched for more than a day (left by an interrupted run).
pub fn remove_stale(base: &std::path::Path, max_age: Duration) {
    let Ok(rd) = std::fs::read_dir(base) else { return };
    for e in rd.flatten() {
        let name = e.file_name();
        if !name.to_string_lossy().starts_with(DIR_PREFIX) {
            continue;
        }
        let Ok(md) = std::fs::symlink_metadata(e.path()) else { continue };
        let old = md.modified().ok().and_then(|m| m.elapsed().ok()).map_or(false, |a| a > max_age);
        if md.is_dir() && old {
            let _ = std::fs::remove_dir_all(e.path());
        }
    }
}

/// Downloads the package and its checksum into `dir` and verifies it. Returns the package path and the text
/// of the `.sha256` (for a second check right before installing). Links must belong to release `tag`.
pub fn download_verified(
    http: &dyn Http,
    tag: &str,
    pkg: &Asset,
    sha: &Asset,
    dir: &std::path::Path,
) -> Result<(std::path::PathBuf, String), String> {
    use std::os::unix::fs::OpenOptionsExt;
    if !safe_name(&pkg.name) || !asset_url_ok(&pkg.url, tag, &pkg.name) || !asset_url_ok(&sha.url, tag, &sha.name) {
        return Err("release asset is not acceptable".into());
    }
    let mut sha_buf = vec![];
    http.fetch(&sha.url, MAX_SHA, &mut sha_buf)?;
    let sha_text = String::from_utf8_lossy(&sha_buf).into_owned();
    let path = dir.join(&pkg.name);
    {
        let mut f = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("{}: {e}", path.display()))?;
        http.fetch(&pkg.url, MAX_PKG, &mut f)?;
    }
    verify_file(&path, &sha_text)?;
    Ok((path, sha_text))
}

// ---- tests ----

#[cfg(test)]
mod tests {
    use super::*;

    const RELEASE: &str = r#"{"tag_name":"v0.3.7","draft":false,"prerelease":false,"assets":[
      {"name":"culumbus-0.3.7-1.x86_64.rpm","browser_download_url":"https://github.com/wladmerk/culumbus-desktop/releases/download/v0.3.7/culumbus-0.3.7-1.x86_64.rpm","size":1000},
      {"name":"culumbus-0.3.7-1.x86_64.rpm.sha256","browser_download_url":"https://github.com/wladmerk/culumbus-desktop/releases/download/v0.3.7/culumbus-0.3.7-1.x86_64.rpm.sha256","size":90},
      {"name":"culumbus_0.3.7_amd64.deb","browser_download_url":"https://github.com/wladmerk/culumbus-desktop/releases/download/v0.3.7/culumbus_0.3.7_amd64.deb","size":1000},
      {"name":"culumbus_0.3.7_amd64.deb.sha256","browser_download_url":"https://github.com/wladmerk/culumbus-desktop/releases/download/v0.3.7/culumbus_0.3.7_amd64.deb.sha256","size":90}]}"#;
    const DEBIAN13: &str = "PRETTY_NAME=\"Debian GNU/Linux 13 (trixie)\"\nID=debian\nVERSION_ID=\"13\"\n";
    const FEDORA44: &str = "NAME=\"Fedora Linux\"\nID=fedora\nVERSION_ID=44\n";
    const UBUNTU: &str = "NAME=\"Ubuntu\"\nID=ubuntu\nID_LIKE=debian\n";
    const MINT: &str = "ID=linuxmint\nID_LIKE=\"ubuntu debian\"\n";

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[test]
    fn version_order() {
        assert!(v("0.3.6~dev13") < v("0.3.6"));
        assert!(v("0.3.6~dev2") < v("0.3.6~dev13"));
        assert!(v("0.3.6") < v("0.3.7"));
        assert!(v("0.3.9") < v("0.3.10"));
        assert!(v("v1.0.0") > v("0.9.9"));
        assert!(Version::parse("0.3.x").is_err() && Version::parse("1.0-rc1").is_err() && Version::parse("").is_err());
    }

    #[test]
    fn zero_padded_versions_compare_equal() {
        assert_eq!(v("0.3.6").cmp(&v("0.3.6.0")), Ordering::Equal);
    }

    #[test]
    fn release_parsing() {
        let r = parse_release(RELEASE).unwrap();
        assert_eq!(r.version, "0.3.7");
        assert_eq!(r.assets.len(), 4);
        assert_eq!(r.assets[0].size, 1000);
        assert!(parse_release(r#"{"tag_name":"v1.0.0","prerelease":true,"assets":[]}"#).is_err());
        assert!(parse_release(r#"{"tag_name":"v1.0.0","draft":true,"assets":[]}"#).is_err());
        assert!(parse_release(r#"{"tag_name":"nightly","assets":[]}"#).is_err());
        assert!(parse_release("not json").is_err());
    }

    #[test]
    fn distro_detection_and_asset_choice() {
        let r = parse_release(RELEASE).unwrap();
        for (os, name) in [
            (DEBIAN13, "culumbus_0.3.7_amd64.deb"),
            (UBUNTU, "culumbus_0.3.7_amd64.deb"),
            (MINT, "culumbus_0.3.7_amd64.deb"),
            (FEDORA44, "culumbus-0.3.7-1.x86_64.rpm"),
        ] {
            let (p, s) = pick_asset(&r, pkg_kind(os).unwrap(), "x86_64").unwrap();
            assert_eq!(p.name, name);
            assert_eq!(s.name, format!("{name}.sha256"));
        }
        assert_eq!(pkg_kind("ID=arch\n"), None);
        assert!(pick_asset(&r, PkgKind::Rpm, "aarch64").is_none());
        assert!(pick_asset(&r, PkgKind::Deb, "riscv64").is_none());
    }

    #[test]
    fn asset_without_checksum_is_not_offered() {
        let mut r = parse_release(RELEASE).unwrap();
        r.assets.retain(|a| !a.name.ends_with(".sha256"));
        assert!(pick_asset(&r, PkgKind::Deb, "x86_64").is_none());
    }

    #[test]
    fn asset_from_foreign_host_is_not_offered() {
        let mut r = parse_release(RELEASE).unwrap();
        for a in r.assets.iter_mut() {
            a.url = a.url.replace("github.com", "evil.example");
        }
        assert!(pick_asset(&r, PkgKind::Deb, "x86_64").is_none());
    }

    #[test]
    fn asset_links_must_belong_to_our_repo_and_tag() {
        let n = "culumbus_0.3.7_amd64.deb";
        let good = format!("https://github.com/{REPO}/releases/download/v0.3.7/{n}");
        assert!(asset_url_ok(&good, "v0.3.7", n));
        assert!(asset_url_ok(&format!("https://api.github.com/repos/{REPO}/releases/assets/12345"), "v0.3.7", n));
        for bad in [
            format!("https://github.com/evil/repo/releases/download/v0.3.7/{n}"),
            format!("https://github.com/{REPO}/releases/download/v0.3.6/{n}"), // other tag
            format!("https://github.com/{REPO}x/releases/download/v0.3.7/{n}"),
            format!("https://github.com/{REPO}/releases/download/v0.3.7/other.deb"),
            format!("https://github.com/{REPO}/releases/download/v0.3.7/{n}?x=1"),
            format!("https://github.com/{REPO}/releases/download/v0.3.7/../v0.3.6/{n}"),
            format!("https://api.github.com/repos/evil/repo/releases/assets/12345"),
            format!("https://api.github.com/repos/{REPO}/releases/assets/12a"),
            format!("https://objects.githubusercontent.com/{n}"),
        ] {
            assert!(!asset_url_ok(&bad, "v0.3.7", n), "{bad}");
        }
        // end to end: a release whose links point at another repo or tag offers nothing
        let other_repo = RELEASE.replace("wladmerk/culumbus-desktop", "evil/repo");
        assert!(pick_asset(&parse_release(&other_repo).unwrap(), PkgKind::Deb, "x86_64").is_none());
        let other_tag = RELEASE.replace("download/v0.3.7/", "download/v0.3.6/");
        assert!(pick_asset(&parse_release(&other_tag).unwrap(), PkgKind::Deb, "x86_64").is_none());
    }

    #[test]
    fn hops_first_request_and_redirects() {
        assert!(hop_allowed(&latest_url(), true));
        assert!(hop_allowed(&format!("https://github.com/{REPO}/releases/download/v1/x.deb"), true));
        assert!(!hop_allowed("https://github.com/evil/repo/releases/download/v1/x.deb", true));
        assert!(!hop_allowed("https://objects.githubusercontent.com/x", true));
        assert!(hop_allowed("https://objects.githubusercontent.com/x?sig=1", false));
        assert!(hop_allowed("https://release-assets.githubusercontent.com/x", false));
        assert!(!hop_allowed("https://github.com/evil/repo/x", false)); // redirect back to github.com is not needed
        assert!(!hop_allowed("https://api.github.com/x", false));
        assert!(!hop_allowed("http://objects.githubusercontent.com/x", false));
    }

    #[test]
    fn exact_asset_names_and_pairs() {
        let mk = |names: &[&str]| Release {
            tag: "v0.3.7".into(),
            version: "0.3.7".into(),
            assets: names
                .iter()
                .map(|n| Asset { name: n.to_string(), url: format!("https://github.com/{REPO}/releases/download/v0.3.7/{n}"), size: 1 })
                .collect(),
        };
        // substring tricks
        let r = mk(&["culumbus_arm64_amd64.deb", "culumbus_arm64_amd64.deb.sha256"]);
        assert!(pick_asset(&r, PkgKind::Deb, "x86_64").is_none());
        assert!(pick_asset(&r, PkgKind::Deb, "aarch64").is_none());
        assert!(pick_asset(&mk(&["xculumbus_0.3.7_amd64.deb", "xculumbus_0.3.7_amd64.deb.sha256"]), PkgKind::Deb, "x86_64").is_none());
        assert!(pick_asset(&mk(&["culumbus-ui_0.3.7_amd64.deb", "culumbus-ui_0.3.7_amd64.deb.sha256"]), PkgKind::Deb, "x86_64").is_none());
        // package without a checksum is skipped, the next complete pair wins
        let r = mk(&["culumbus_0.3.7_amd64.deb", "culumbus_0.3.7_arm64.deb", "culumbus_0.3.7_arm64.deb.sha256"]);
        assert!(pick_asset(&r, PkgKind::Deb, "x86_64").is_none());
        assert_eq!(pick_asset(&r, PkgKind::Deb, "aarch64").unwrap().0.name, "culumbus_0.3.7_arm64.deb");
        let r = mk(&[
            "culumbus_0.3.7_amd64.deb", // no sha
            "culumbus_0.3.7-2_amd64.deb",
            "culumbus_0.3.7-2_amd64.deb.sha256",
        ]);
        assert_eq!(pick_asset(&r, PkgKind::Deb, "x86_64").unwrap().0.name, "culumbus_0.3.7-2_amd64.deb");
        // other release version in the name
        assert!(pick_asset(&mk(&["culumbus_0.3.6_amd64.deb", "culumbus_0.3.6_amd64.deb.sha256"]), PkgKind::Deb, "x86_64").is_none());
        assert_eq!(parse_pkg_name("culumbus-0.3.7-1.fc44.x86_64.rpm", PkgKind::Rpm), Some(("0.3.7".into(), "x86_64".into())));
        assert_eq!(parse_pkg_name("culumbus-0.3.7.rpm", PkgKind::Rpm), None);
        assert_eq!(parse_pkg_name("culumbus_0.3.7_amd64.deb", PkgKind::Rpm), None);
    }

    #[test]
    fn strict_release_flags_and_tag() {
        let mk = |flags: &str, tag: &str| format!(r#"{{"tag_name":"{tag}",{flags}"assets":[]}}"#);
        assert!(parse_release(&mk(r#""draft":false,"prerelease":false,"#, "v1.0.0")).is_ok());
        for flags in ["", r#""draft":false,"#, r#""prerelease":false,"#, r#""draft":"false","prerelease":false,"#, r#""draft":null,"prerelease":false,"#] {
            assert!(parse_release(&mk(flags, "v1.0.0")).is_err(), "{flags}");
        }
        let ok = r#""draft":false,"prerelease":false,"#;
        for tag in [" v1.0.0", "v1.0.0\n", "v1.0.0 ", "v1 .0", "v1.0.0/../x", &format!("v1.{}", "0.".repeat(20))] {
            assert!(parse_release(&mk(ok, tag)).is_err(), "{tag:?}");
        }
    }

    #[test]
    fn package_metadata_parsing() {
        let deb = "Package: culumbus\nVersion: 0.3.7-1\nArchitecture: amd64\n";
        assert_eq!(parse_meta(PkgKind::Deb, deb).unwrap(), PkgMeta { name: "culumbus".into(), version: "0.3.7-1".into(), arch: "amd64".into(), epoch: String::new() });
        assert!(parse_meta(PkgKind::Deb, "Architecture: amd64\nVersion: 1\nPackage: culumbus\n").is_ok()); // order is free
        assert_eq!(parse_meta(PkgKind::Rpm, "culumbus (none) 0.3.7-1 x86_64\n").unwrap().arch, "x86_64");
        assert_eq!(parse_meta(PkgKind::Rpm, "culumbus 999 0.3.7-1 x86_64\n").unwrap().epoch, "999");
        for bad in [
            "Package: culumbus\nVersion: 0.3.7-1\n",
            "Package: culumbus\nVersion: 0.3.7-1\nArchitecture: amd64\nDepends: x\n",
            "Package: culumbus\nPackage: culumbus\nArchitecture: amd64\n",
            "Package: culumbus extra\nVersion: 1\nArchitecture: amd64\n",
            "Package: culumbus\n\nVersion: 1\nArchitecture: amd64\n",
            "Package: culumbus\r\nVersion: 1\nArchitecture: amd64\n",
            "",
        ] {
            assert!(parse_meta(PkgKind::Deb, bad).is_err(), "{bad:?}");
        }
        for bad in ["culumbus 0.3.7-1 x86_64\n", "culumbus (none)  0.3.7-1 x86_64\n", "culumbus (none) 0.3.7-1 x86_64 x\n", "culumbus\n(none) 0.3.7-1 x86_64\n", "a b\nc d e f\n", "culumbus (none) 0.3.7-1 x86\t64\n", "culumbus (x) 0.3.7-1 x86_64\n"] {
            assert!(parse_meta(PkgKind::Rpm, bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn package_metadata_checks_and_rollback_guard() {
        let rel = parse_release(RELEASE).unwrap();
        let m = |n: &str, v: &str, a: &str| PkgMeta { name: n.into(), version: v.into(), arch: a.into(), epoch: "(none)".into() };
        let ok = m("culumbus", "0.3.7-1", "amd64");
        assert!(check_meta(&ok, PkgKind::Deb, &rel, "x86_64", "0.3.6~dev13").is_ok());
        assert!(check_meta(&m("culumbus", "0.3.7-3", "amd64"), PkgKind::Deb, &rel, "x86_64", "0.3.6").is_ok()); // any revision
        assert!(check_meta(&m("culumbus", "0.3.7-1", "x86_64"), PkgKind::Rpm, &rel, "x86_64", "0.3.6").is_ok()); // epoch (none)
        let mut e = m("culumbus", "0.3.7-1", "x86_64");
        for ep in ["999", "0", "1"] {
            e.epoch = ep.into();
            assert!(check_meta(&e, PkgKind::Rpm, &rel, "x86_64", "0.3.6").is_err(), "epoch {ep}");
        }
        assert!(check_meta(&m("evil", "0.3.7-1", "amd64"), PkgKind::Deb, &rel, "x86_64", "0.3.6").is_err());
        assert!(check_meta(&m("culumbus-ui", "0.3.7-1", "amd64"), PkgKind::Deb, &rel, "x86_64", "0.3.6").is_err());
        assert!(check_meta(&m("culumbus", "0.3.7-1", "arm64"), PkgKind::Deb, &rel, "x86_64", "0.3.6").is_err());
        assert!(check_meta(&m("culumbus", "0.3.8-1", "amd64"), PkgKind::Deb, &rel, "x86_64", "0.3.6").is_err()); // not the release
        // downgrade: package equal to or older than the installed build
        assert!(check_meta(&ok, PkgKind::Deb, &rel, "x86_64", "0.3.7").is_err());
        assert!(check_meta(&ok, PkgKind::Deb, &rel, "x86_64", "0.4.0").is_err());
    }

    #[test]
    fn install_paths_and_cache_base() {
        let p = std::path::Path::new("/c/culumbus-update-1/x.deb");
        assert_eq!(
            install_command("/usr/bin/apt", Some("/usr/bin/sudo"), p).unwrap(),
            ["/usr/bin/sudo", "/usr/bin/apt", "install", "-y", "/c/culumbus-update-1/x.deb"]
        );
        assert_eq!(install_command("/usr/bin/dnf", None, p).unwrap()[0], "/usr/bin/dnf");
        assert!(install_command("apt", None, p).is_err());
        assert!(install_command("/usr/bin/apt", Some("sudo"), p).is_err());
        assert!(install_command("/usr/bin/apt", None, std::path::Path::new("x.deb")).is_err());
        assert!(install_command("/usr/bin/apt", None, std::path::Path::new("-oAPT::x.deb")).is_err());
        assert_eq!(cache_base(Some("/x/cache"), Some("/home/u")).unwrap(), std::path::Path::new("/x/cache"));
        assert_eq!(cache_base(Some("relative"), Some("/home/u")).unwrap(), std::path::Path::new("/home/u/.cache"));
        assert_eq!(cache_base(Some("-evil"), Some("/home/u")).unwrap(), std::path::Path::new("/home/u/.cache"));
        assert_eq!(cache_base(None, Some("/home/u")).unwrap(), std::path::Path::new("/home/u/.cache"));
        assert!(cache_base(None, Some("home")).is_none() && cache_base(None, None).is_none());
    }

    #[test]
    fn stale_update_dirs_are_removed() {
        let base = std::env::temp_dir().join(format!("culumbus-update-stale-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&base);
        let old = base.join("culumbus-update-1-1");
        let fresh = base.join("culumbus-update-2-2");
        let other = base.join("something-else");
        for d in [&old, &fresh, &other] {
            std::fs::create_dir_all(d.join("sub")).unwrap();
        }
        let two_days = std::time::SystemTime::now() - Duration::from_secs(2 * 86400);
        for d in [&old, &other] {
            std::fs::File::open(d).unwrap().set_modified(two_days).unwrap();
        }
        remove_stale(&base, Duration::from_secs(86400));
        assert!(!old.exists() && fresh.exists() && other.exists());
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn url_allow_list() {
        for ok in [
            "https://api.github.com/repos/a/b/releases/latest",
            "https://github.com/a/b/releases/download/v1/x.deb",
            "https://objects.githubusercontent.com/x?y=1",
            "https://release-assets.githubusercontent.com/x",
            "https://GitHub.com/a",
        ] {
            assert!(url_allowed(ok), "{ok}");
        }
        for bad in [
            "http://github.com/a",
            "https://evil.example/a",
            "https://github.com.evil.example/a",
            "https://evil.example/https://github.com/",
            "https://github.com@evil.example/a",
            "https://evil.example@github.com/a",
            "https://github.com:8443/a",
            "https://github.com:443@evil.example/",
            "https://github.com\\@evil.example/",
            "https://evilgithub.com/a",
            "https://sub.github.com/a",
            "https://github.com /a",
            "//github.com/a",
            "ftp://github.com/a",
            "https://",
            "",
        ] {
            assert!(!url_allowed(bad), "{bad}");
        }
    }

    #[test]
    fn checksum_parsing_and_verification() {
        let good = "a".repeat(64);
        assert_eq!(parse_sha256(&format!("{}  file.deb\n", good.to_uppercase())), Some(good.clone()));
        assert_eq!(parse_sha256("short"), None);
        assert_eq!(parse_sha256(&"g".repeat(64)), None);

        let dir = std::env::temp_dir().join(format!("culumbus-update-test-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let f = dir.join("pkg.deb");
        std::fs::write(&f, b"hello").unwrap();
        // sha256("hello")
        let h = "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824";
        assert!(verify_file(&f, &format!("{h}  pkg.deb")).is_ok());
        std::fs::write(&f, b"hellO").unwrap(); // swapped content
        assert!(verify_file(&f, &format!("{h}  pkg.deb")).unwrap_err().contains("mismatch"));
        assert!(verify_file(&f, "garbage").is_err());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn evaluate_and_status_json() {
        let r = parse_release(RELEASE).unwrap();
        let i = evaluate(&r, "0.3.6~dev13", FEDORA44, "x86_64", 1700000000).unwrap();
        assert!(i.available);
        assert_eq!(
            info_json(&Some(i)),
            json!({"current":"0.3.6~dev13","latest":"0.3.7","available":true,
                   "asset":"culumbus-0.3.7-1.x86_64.rpm","checked_at":1700000000u64})
        );
        let same = evaluate(&r, "0.3.7", DEBIAN13, "x86_64", 5).unwrap();
        assert!(!same.available);
        let newer = evaluate(&r, "0.4.0", DEBIAN13, "x86_64", 5).unwrap();
        assert!(!newer.available);
        let unknown = evaluate(&r, "0.3.0", "ID=arch\n", "x86_64", 5).unwrap();
        assert!(unknown.available && unknown.asset.is_none());
        assert_eq!(info_json(&Some(unknown))["asset"], Value::Null);
        assert_eq!(info_json(&None), Value::Null);
    }

    struct Fake {
        body: Result<String, String>,
        calls: std::cell::Cell<u32>,
    }
    impl Http for Fake {
        fn fetch(&self, url: &str, _limit: u64, out: &mut dyn Write) -> Result<(), String> {
            self.calls.set(self.calls.get() + 1);
            assert_eq!(url, latest_url());
            out.write_all(self.body.clone()?.as_bytes()).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn tick_off_does_not_touch_the_network() {
        let f = Fake { body: Ok(RELEASE.into()), calls: Default::default() };
        let state = Mutex::new(Some(UpdateInfo { current: "a".into(), latest: "b".into(), available: true, asset: None, checked_at: 1 }));
        tick(&f, &|| false, 1000, 0, &state);
        assert_eq!(f.calls.get(), 0);
        assert!(state.lock().unwrap().is_none());
    }

    #[test]
    fn tick_checks_when_due_and_waits_otherwise() {
        let f = Fake { body: Ok(RELEASE.into()), calls: Default::default() };
        let state = Mutex::new(None);
        let next = tick(&f, &|| true, 1000, 0, &state);
        assert_eq!((f.calls.get(), next), (1, 1000 + EVERY));
        let info = state.lock().unwrap().clone().unwrap();
        assert_eq!((info.latest.as_str(), info.checked_at), ("0.3.7", 1000));
        assert_eq!(tick(&f, &|| true, 2000, next, &state), next); // not due yet
        assert_eq!(f.calls.get(), 1);
    }

    #[test]
    fn tick_does_not_publish_when_switched_off_during_the_request() {
        let f = Fake { body: Ok(RELEASE.into()), calls: Default::default() };
        let state = Mutex::new(None);
        // the setting reads `on` before the request and `off` after it
        let reads = std::cell::Cell::new(0);
        let en = || {
            reads.set(reads.get() + 1);
            reads.get() == 1
        };
        tick(&f, &en, 1000, 0, &state);
        assert_eq!(f.calls.get(), 1);
        assert!(state.lock().unwrap().is_none());
    }

    #[test]
    fn tick_error_after_switch_off_clears_published_state() {
        let f = Fake { body: Err("network: down".into()), calls: Default::default() };
        let old = UpdateInfo { current: "a".into(), latest: "b".into(), available: true, asset: None, checked_at: 1 };
        let state = Mutex::new(Some(old));
        let reads = std::cell::Cell::new(0);
        let en = || {
            reads.set(reads.get() + 1);
            reads.get() == 1
        };
        let next = tick(&f, &en, 1000, 0, &state);
        assert!(state.lock().unwrap().is_none());
        assert_eq!(next, 1000, "checks again at once when switched on");
    }

    #[test]
    fn checker_wakes_every_minute() {
        assert_eq!(TICK, Duration::from_secs(60));
    }

    #[test]
    fn tick_error_keeps_state_empty_and_retries_later() {
        let f = Fake { body: Err("network: down".into()), calls: Default::default() };
        let state = Mutex::new(None);
        assert_eq!(tick(&f, &|| true, 1000, 0, &state), 1000 + RETRY);
        assert!(state.lock().unwrap().is_none());
    }

    struct Files;
    impl Http for Files {
        fn fetch(&self, url: &str, _l: u64, out: &mut dyn Write) -> Result<(), String> {
            let body: &[u8] = if url.ends_with(".sha256") {
                b"2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824  culumbus_0.3.7_amd64.deb\n"
            } else {
                b"hello"
            };
            out.write_all(body).map_err(|e| e.to_string())
        }
    }

    #[test]
    fn download_verifies_and_temp_dir_is_removed() {
        let r = parse_release(RELEASE).unwrap();
        let (p, s) = pick_asset(&r, PkgKind::Deb, "x86_64").unwrap();
        let base = std::env::temp_dir().join(format!("culumbus-update-base-{}", std::process::id()));
        let path;
        {
            let t = TempDir::create_in(&base).unwrap();
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(std::fs::metadata(&t.0).unwrap().permissions().mode() & 0o777, 0o700);
            let (pp, text) = download_verified(&Files, "v0.3.7", p, s, &t.0).unwrap();
            path = pp;
            assert!(parse_sha256(&text).is_some());
            assert!(path.is_file());
            std::fs::write(&path, b"tampered").unwrap();
            assert!(verify_file(&path, "2cf24dba5fb0a30e26e83b2ac5b9e29e1b161e5c1fa7425e73043362938b9824").is_err());
            let dir = t.0.clone();
            drop(t);
            assert!(!dir.exists());
        }
        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn download_refuses_bad_assets() {
        let bad = Asset { name: "../x.deb".into(), url: "https://github.com/x".into(), size: 1 };
        let ok = Asset { name: "culumbus_1_amd64.deb.sha256".into(), url: "https://github.com/x".into(), size: 1 };
        assert!(download_verified(&Files, "v0.3.7", &bad, &ok, std::path::Path::new("/nonexistent")).is_err());
        let r = parse_release(RELEASE).unwrap();
        let (p, s) = pick_asset(&r, PkgKind::Deb, "x86_64").unwrap();
        // the same assets under another tag are refused
        assert!(download_verified(&Files, "v0.3.8", p, s, std::path::Path::new("/nonexistent")).is_err());
    }

    #[test]
    fn build_version_is_parseable() {
        assert!(Version::parse(build_version()).is_ok());
    }
}
