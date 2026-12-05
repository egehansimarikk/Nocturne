//! İndirilen Linux sürüm dosyasını kurar (`.deb`, `.rpm`, `.tar.gz`).
//!
//! [`plan_install`] yan etkisizdir: hangi komutların çalışacağına karar verir.
//! [`execute`] planı arka plan iş parçacığında uygular.
//!
//! Değişmez (atomic) dağıtımlarda (Kōon OS, Fedora Silverblue/Kinoite, Bazzite,
//! SteamOS) güncelleme yalnızca kullanıcı alanında yapılır: `.tar.gz` açılır,
//! `~/.local/bin/nocturne-deezer` atomik olarak değiştirilir, `.desktop` girdisi
//! ve simge yenilenir. `sudo` ya da sistem yeniden başlatması gerekmez.

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// İkili, `.desktop` ve simge adı; Wayland app_id'si de budur.
pub const APP_NAME: &str = "nocturne-deezer";
/// v0.2.5 ve öncesinin ikili, `.desktop` ve simge adı.
const LEGACY_NAME: &str = "nocturne";
/// `.deb` ve `.rpm` paketlerinin ikiliyi kurduğu yer (bkz. `installer/linux/package.sh`).
const PACKAGED_BINARY: &str = "/usr/bin/nocturne-deezer";
/// `.tar.gz` içindeki kök dizin (bkz. `installer/linux/package.sh`).
const TARBALL_DIR: &str = "nocturne-linux-x86_64";
/// Arşivden yalnızca bu kalıba uyan üyeler açılır: ikili, eski adlı sabit bağı,
/// `.desktop` ve simge. Eski ad sabit bağın verisini taşıdığı için açılmalıdır.
const TARBALL_PATTERN: &str = "nocturne-linux-x86_64/nocturne*";
/// `installer/linux/nocturne-deezer.desktop`; eski kurulumu taşırken yazılır.
pub const DESKTOP_ENTRY: &str = include_str!("../installer/linux/nocturne-deezer.desktop");
/// Root olarak çalışacak araçlar yalnızca bu dizinlerde aranır; kullanıcının
/// `PATH` değişkenine eklenmiş bir `apt-get` yükseltilmiş yetkiyle çalışmamalı.
pub(crate) const SYSTEM_BIN_DIRS: [&str; 4] = ["/usr/bin", "/bin", "/usr/sbin", "/sbin"];
/// Korumalı bir dizindeki ikiliyi root olarak değiştirir. Yeni dosya hedefin
/// yanına yazılıp `mv` ile yerine alınır; hedef hiçbir an yarım kalmaz.
/// `$1`: yeni ikili, `$2`: hedef. Yollar kabuk metnine gömülmez.
const ELEVATED_REPLACE_SCRIPT: &str = r#"tmp="$2.update-$$"
if install -m 755 -- "$1" "$tmp" && mv -f -- "$tmp" "$2"; then exit 0; fi
rm -f -- "$tmp"
exit 1"#;
const ERROR_DETAIL_LIMIT: usize = 240;

/// `/etc/os-release` içindeki `ID` değeri bunlardan biriyse sistem değişmez sayılır
/// (ostree kullanmayan atomic dağıtımlar).
const ATOMIC_OS_IDS: [&str; 1] = ["koon-os"];

/// Kök dosya sistemi salt okunur, paketler `rpm-ostree` ile katmanlanır.
/// `ostree_booted`: `/run/ostree-booted` var mı; `os_release`: `/etc/os-release` içeriği.
pub fn is_atomic_system(ostree_booted: bool, os_release: &str) -> bool {
    ostree_booted
        || os_release.lines().any(|line| {
            line.trim()
                .strip_prefix("ID=")
                .map(|id| id.trim().trim_matches(['"', '\'']))
                .is_some_and(|id| ATOMIC_OS_IDS.contains(&id))
        })
}

/// Çalışan sistemi denetler; dosya okuduğu için arka plan iş parçacığında çağrılır.
pub fn host_is_atomic() -> bool {
    is_atomic_system(
        Path::new("/run/ostree-booted").exists(),
        &fs::read_to_string("/etc/os-release").unwrap_or_default(),
    )
}

/// `~/.local/bin`: kullanıcı alanı kurulumunun ikili dizini.
pub fn user_bin_dir(home: &Path) -> PathBuf {
    home.join(".local/bin")
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetFormat {
    Deb,
    Rpm,
    TarGz,
}

impl AssetFormat {
    /// AppImage ve diğer dosyalar uygulama içinden kurulmaz.
    pub fn from_path(path: &Path) -> Option<Self> {
        let name = path.file_name()?.to_str()?.to_ascii_lowercase();
        if name.ends_with(".deb") {
            Some(Self::Deb)
        } else if name.ends_with(".rpm") {
            Some(Self::Rpm)
        } else if name.ends_with(".tar.gz") {
            Some(Self::TarGz)
        } else {
            None
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallError {
    /// Kimlik doğrulama penceresi kapatıldı (`pkexec` 126).
    Cancelled,
    /// Yetki verilmedi ya da alınamadı, örneğin polkit aracısı yok (`pkexec` 127).
    NotAuthorized(String),
    PkexecMissing,
    /// Gereken araç sistemde yok.
    ToolMissing(&'static str),
    UnsupportedAsset,
    /// Çalışan ikili paket yöneticisine ait; arşivle üzerine yazılmaz.
    ManagedBinary(PathBuf),
    /// Değişmez sistemde `.deb` / `.rpm` kurulmaz; `rpm-ostree` gerekir.
    ImmutableSystem,
    Failed(String),
}

/// Sistem araçlarının tam yolları; testlerde elle verilir.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemTools {
    pub pkexec: Option<PathBuf>,
    pub apt_get: Option<PathBuf>,
    pub dnf: Option<PathBuf>,
    pub rpm: Option<PathBuf>,
    pub tar: Option<PathBuf>,
}

impl SystemTools {
    pub fn detect() -> Self {
        Self {
            pkexec: find_system_tool("pkexec"),
            apt_get: find_system_tool("apt-get"),
            dnf: find_system_tool("dnf"),
            rpm: find_system_tool("rpm"),
            tar: find_system_tool("tar"),
        }
    }
}

fn find_system_tool(name: &str) -> Option<PathBuf> {
    SYSTEM_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| path.is_file())
}

/// Kurulumun gerçekleştiği ana makine; testlerde elle verilir.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct HostInfo<'a> {
    pub home: Option<&'a Path>,
    /// Bkz. [`is_atomic_system`].
    pub atomic: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandSpec {
    pub program: PathBuf,
    pub args: Vec<OsString>,
    /// `pkexec` ile çalışıyor: 126/127 çıkış kodları yetkilendirmeye aittir.
    pub elevated: bool,
}

impl CommandSpec {
    pub(crate) fn new<I>(program: &Path, args: I, elevated: bool) -> Self
    where
        I: IntoIterator,
        I::Item: Into<OsString>,
    {
        Self {
            program: program.to_path_buf(),
            args: args.into_iter().map(Into::into).collect(),
            elevated,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Replacement {
    /// Hedef dizin yazılabilir: yetki istemeden yeniden adlandırılır.
    Direct,
    Elevated(CommandSpec),
}

/// Kullanıcı alanı masaüstü entegrasyonu (`~/.local/share`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UserDesktopDirs {
    pub applications: PathBuf,
    /// `hicolor/256x256/apps`
    pub icons: PathBuf,
}

impl UserDesktopDirs {
    pub fn for_home(home: &Path) -> Self {
        let share = home.join(".local/share");
        Self {
            applications: share.join("applications"),
            icons: share.join("icons/hicolor/256x256/apps"),
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum InstallPlan {
    Package {
        command: CommandSpec,
        restart_path: PathBuf,
    },
    Tarball {
        extract: CommandSpec,
        new_binary: PathBuf,
        /// Değiştirilen ve yeniden başlatılan ikili.
        target: PathBuf,
        replacement: Replacement,
        /// Eski adlı `~/.local/bin/nocturne`; yeni ikiliye sembolik bağ olur.
        legacy_link: Option<PathBuf>,
        /// Hedef `~/.local/bin` içindeyse `.desktop` ve simge de yenilenir.
        desktop: Option<UserDesktopDirs>,
    },
}

/// `current_exe` uygulama açılırken okunmuş yol olmalı: ikili değiştirildikten
/// sonra Linux aynı yolu " (deleted)" ekiyle bildirir. `work_dir`, arşivin
/// açılacağı boş ve yalnızca kullanıcıya ait dizindir. `target_writable`,
/// ikilinin bulunduğu dizinde yetkisiz dosya oluşturulup oluşturulamadığıdır.
pub fn plan_install(
    asset: &Path,
    current_exe: &Path,
    work_dir: &Path,
    target_writable: bool,
    tools: &SystemTools,
    host: HostInfo<'_>,
) -> Result<InstallPlan, InstallError> {
    let format = AssetFormat::from_path(asset).ok_or(InstallError::UnsupportedAsset)?;
    // apt-get, "/" içermeyen bir değeri dosya yolu değil paket adı sayar; göreli
    // yollar ayrıca "-" ile başlayıp seçenek gibi okunabilir.
    if !asset.is_absolute() {
        return Err(InstallError::UnsupportedAsset);
    }
    // Salt okunur /usr: dnf / apt-get ya çalışmaz ya da sistemi bozar.
    if host.atomic && matches!(format, AssetFormat::Deb | AssetFormat::Rpm) {
        return Err(InstallError::ImmutableSystem);
    }
    let pkexec = || tools.pkexec.as_deref().ok_or(InstallError::PkexecMissing);
    let package = |manager: &Path, flags: &[&str]| -> Result<InstallPlan, InstallError> {
        let mut args: Vec<OsString> = vec![manager.into()];
        args.extend(flags.iter().map(OsString::from));
        args.push(asset.into());
        Ok(InstallPlan::Package {
            command: CommandSpec::new(pkexec()?, args, true),
            restart_path: PathBuf::from(PACKAGED_BINARY),
        })
    };

    match format {
        AssetFormat::Deb => {
            let apt_get = tools
                .apt_get
                .as_deref()
                .ok_or(InstallError::ToolMissing("apt-get"))?;
            package(apt_get, &["install", "-y"])
        }
        AssetFormat::Rpm => match (tools.dnf.as_deref(), tools.rpm.as_deref()) {
            (Some(dnf), _) => package(dnf, &["install", "-y"]),
            (None, Some(rpm)) => package(rpm, &["-Uvh"]),
            (None, None) => Err(InstallError::ToolMissing("dnf / rpm")),
        },
        AssetFormat::TarGz => {
            if current_exe.starts_with("/usr") && !current_exe.starts_with("/usr/local") {
                return Err(InstallError::ManagedBinary(current_exe.to_path_buf()));
            }
            let tar = tools
                .tar
                .as_deref()
                .ok_or(InstallError::ToolMissing("tar"))?;
            let new_binary = work_dir.join(TARBALL_DIR).join(APP_NAME);
            let extract = CommandSpec::new(
                tar,
                [
                    OsString::from("-xzf"),
                    asset.into(),
                    "-C".into(),
                    work_dir.into(),
                    "--no-same-owner".into(),
                    // Yalnızca ikili, .desktop ve simge açılır; diğer girdiler yazılmaz.
                    "--wildcards".into(),
                    TARBALL_PATTERN.into(),
                ],
                false,
            );

            // v0.2.5 ve öncesinin `~/.local/bin/nocturne` kurulumu yeni ada taşınır.
            let local_bin = host.home.map(user_bin_dir);
            let (target, legacy_link) = match &local_bin {
                Some(bin) if current_exe == bin.join(LEGACY_NAME) => {
                    (bin.join(APP_NAME), Some(current_exe.to_path_buf()))
                }
                _ => (current_exe.to_path_buf(), None),
            };
            let desktop = match (host.home, &local_bin) {
                (Some(home), Some(bin)) if target.parent() == Some(bin.as_path()) => {
                    Some(UserDesktopDirs::for_home(home))
                }
                _ => None,
            };

            let replacement = if target_writable {
                Replacement::Direct
            } else {
                Replacement::Elevated(CommandSpec::new(
                    pkexec()?,
                    [
                        OsString::from("/bin/sh"),
                        "-c".into(),
                        ELEVATED_REPLACE_SCRIPT.into(),
                        "nocturne-update".into(),
                        new_binary.clone().into(),
                        target.clone().into(),
                    ],
                    true,
                ))
            };
            Ok(InstallPlan::Tarball {
                extract,
                new_binary,
                target,
                replacement,
                legacy_link,
                desktop,
            })
        }
    }
}

/// Başarısız bir komutun çıkış kodunu ve çıktısını hataya çevirir.
fn classify_failure(elevated: bool, code: Option<i32>, output: &str) -> InstallError {
    let lines = || {
        output
            .lines()
            .map(str::trim)
            .filter(|line| !line.is_empty())
    };
    // apt "E:", dnf ve rpm "error:" ile başlayan satırda asıl nedeni yazar.
    let reason = lines()
        .rfind(|line| line.starts_with("E:") || line.to_ascii_lowercase().starts_with("error"))
        .or_else(|| lines().next_back());
    let detail: String = match reason {
        Some(reason) => reason.chars().take(ERROR_DETAIL_LIMIT).collect(),
        None => match code {
            Some(code) => format!("exit code {code}"),
            None => "terminated by signal".to_string(),
        },
    };
    match code {
        Some(126) if elevated => InstallError::Cancelled,
        Some(127) if elevated => InstallError::NotAuthorized(detail),
        _ => InstallError::Failed(detail),
    }
}

/// Çıktı boru yerine dosyaya yazılır: kurulum sürerken uygulama kapatılırsa
/// paket yöneticisi kırık boru yüzünden yarıda kesilmez.
pub(crate) fn run_command(spec: &CommandSpec, log_path: &Path) -> Result<(), InstallError> {
    let io_error = |error: std::io::Error| InstallError::Failed(error.to_string());
    let log = fs::File::create(log_path).map_err(io_error)?;
    let status = Command::new(&spec.program)
        .args(&spec.args)
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(io_error)?)
        .stderr(log)
        .status()
        .map_err(io_error)?;
    if status.success() {
        return Ok(());
    }
    let output = fs::read(log_path).unwrap_or_default();
    Err(classify_failure(
        spec.elevated,
        status.code(),
        &String::from_utf8_lossy(&output),
    ))
}

/// Arşivden çıkan dosyanın gerçekten bir Linux ikilisi olduğunu doğrular.
fn verify_binary(path: &Path) -> Result<(), InstallError> {
    let invalid =
        || InstallError::Failed(format!("invalid binary in archive: {TARBALL_DIR}/{APP_NAME}"));
    let metadata = fs::symlink_metadata(path).map_err(|_| invalid())?;
    if !metadata.is_file() {
        return Err(invalid());
    }
    let mut magic = [0u8; 4];
    fs::File::open(path)
        .and_then(|mut file| file.read_exact(&mut magic))
        .map_err(|_| invalid())?;
    if &magic != b"\x7fELF" {
        return Err(invalid());
    }
    Ok(())
}

/// Hedefin yanında geçici bir ad; aynı dizinde olduğu için `rename` atomiktir.
fn staged_path(target: &Path, tag: &str) -> PathBuf {
    let mut name = target.as_os_str().to_owned();
    name.push(format!(".{tag}-{}", std::process::id()));
    PathBuf::from(name)
}

/// `input` içeriğini hedefin dizinine yazıp `rename` ile yerine alır. Aynı dosya
/// sisteminde `rename` atomiktir; çalışan ikilinin üzerine yazmak da güvenlidir.
fn write_atomically(input: &mut impl Read, target: &Path, mode: u32) -> std::io::Result<()> {
    let staged = staged_path(target, "update");
    let result = (|| {
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(mode)
            .open(&staged)?;
        std::io::copy(input, &mut output)?;
        output.flush()?;
        // `mode` umask'ten etkilenir.
        output.set_permissions(fs::Permissions::from_mode(mode))?;
        output.sync_all()?;
        drop(output);
        fs::rename(&staged, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
}

fn replace_atomically(source: &Path, target: &Path) -> std::io::Result<()> {
    write_atomically(&mut fs::File::open(source)?, target, 0o755)
}

/// `link` yolunu atomik olarak `points_to` hedefine giden sembolik bağ yapar.
fn replace_with_symlink(points_to: &Path, link: &Path) -> std::io::Result<()> {
    let staged = staged_path(link, "link");
    let _ = fs::remove_file(&staged);
    std::os::unix::fs::symlink(points_to, &staged)?;
    fs::rename(&staged, link).inspect_err(|_| {
        let _ = fs::remove_file(&staged);
    })
}

/// `~/.local/share` altındaki `.desktop` girdisini ve simgeyi yazar, eski adlı
/// girdiyi kaldırır ve menü önbelleğini yeniler. `None` olan dosya atlanır.
pub fn install_user_desktop_entry(
    dirs: &UserDesktopDirs,
    desktop_entry: Option<&[u8]>,
    icon: Option<&[u8]>,
) -> std::io::Result<()> {
    if let Some(mut bytes) = desktop_entry {
        fs::create_dir_all(&dirs.applications)?;
        let target = dirs.applications.join(format!("{APP_NAME}.desktop"));
        write_atomically(&mut bytes, &target, 0o644)?;
    }
    if let Some(mut bytes) = icon {
        fs::create_dir_all(&dirs.icons)?;
        write_atomically(&mut bytes, &dirs.icons.join(format!("{APP_NAME}.png")), 0o644)?;
    }

    // install.sh'in kurduğu eski girdi; başka bir "nocturne" uygulamasına dokunulmaz.
    let legacy_entry = dirs.applications.join(format!("{LEGACY_NAME}.desktop"));
    let is_ours = fs::read_to_string(&legacy_entry)
        .is_ok_and(|text| text.lines().any(|line| line.trim() == "Name=Nocturne"));
    if is_ours {
        let _ = fs::remove_file(&legacy_entry);
        let _ = fs::remove_file(dirs.icons.join(format!("{LEGACY_NAME}.png")));
    }

    if let Some(tool) = find_system_tool("update-desktop-database") {
        let _ = Command::new(tool)
            .arg(&dirs.applications)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
    }
    Ok(())
}

/// Planı uygular ve yeniden başlatılacak ikiliyi döndürür. `log_dir` var olmalı.
fn execute(plan: &InstallPlan, log_dir: &Path) -> Result<PathBuf, InstallError> {
    let log_path = log_dir.join("install.log");
    match plan {
        InstallPlan::Package {
            command,
            restart_path,
        } => {
            run_command(command, &log_path)?;
            Ok(restart_path.clone())
        }
        InstallPlan::Tarball {
            extract,
            new_binary,
            target,
            replacement,
            legacy_link,
            desktop,
        } => {
            run_command(extract, &log_path)?;
            verify_binary(new_binary)?;
            match replacement {
                Replacement::Direct => replace_atomically(new_binary, target)
                    .map_err(|error| InstallError::Failed(error.to_string()))?,
                Replacement::Elevated(command) => run_command(command, &log_path)?,
            }
            // İkili yerindeyse güncelleme tamamdır; aşağıdakiler başarısız olsa da
            // yeni sürüm çalışır.
            if let Some(link) = legacy_link
                && let Err(error) = replace_with_symlink(Path::new(APP_NAME), link)
            {
                eprintln!("[Updater] Eski ikili bağlanamadı ({}): {error}", link.display());
            }
            if let Some(dirs) = desktop {
                let extracted = new_binary.parent().unwrap_or(log_dir);
                let read = |name: String| fs::read(extracted.join(name)).ok();
                let entry = read(format!("{APP_NAME}.desktop"));
                let icon = read(format!("{APP_NAME}.png"));
                if let Err(error) =
                    install_user_desktop_entry(dirs, entry.as_deref(), icon.as_deref())
                {
                    eprintln!("[Updater] Masaüstü girdisi yenilenemedi: {error}");
                }
            }
            Ok(target.clone())
        }
    }
}

/// Yalnızca kullanıcının erişebildiği geçici dizin; kapsam bitince silinir.
pub(crate) struct WorkDir(PathBuf);

impl WorkDir {
    fn create() -> std::io::Result<Self> {
        Self::create_named("nocturne-update")
    }

    /// `prefix` ile başlayan yeni bir dizin oluşturur.
    pub(crate) fn create_named(prefix: &str) -> std::io::Result<Self> {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |elapsed| elapsed.as_nanos());
        for attempt in 0..16u32 {
            let path = std::env::temp_dir()
                .join(format!("{prefix}-{}-{nanos}-{attempt}", std::process::id()));
            // Var olan bir dizin kullanılmaz: başkası önceden oluşturmuş olabilir.
            match fs::DirBuilder::new().mode(0o700).create(&path) {
                Ok(()) => return Ok(Self(path)),
                Err(error) if error.kind() == ErrorKind::AlreadyExists => {}
                Err(error) => return Err(error),
            }
        }
        Err(ErrorKind::AlreadyExists.into())
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}

impl Drop for WorkDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn is_dir_writable(dir: &Path) -> bool {
    let probe = dir.join(format!(".nocturne-write-test-{}", std::process::id()));
    let created = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)
        .is_ok();
    if created {
        let _ = fs::remove_file(&probe);
    }
    created
}

/// İndirilen dosyayı kurar. Parola penceresini beklediği için yalnızca arka plan
/// iş parçacığından çağrılır.
pub fn install_asset(asset: &Path, current_exe: &Path) -> Result<PathBuf, InstallError> {
    let home = dirs::home_dir();
    install_asset_on(
        asset,
        current_exe,
        HostInfo {
            home: home.as_deref(),
            atomic: host_is_atomic(),
        },
    )
}

fn install_asset_on(
    asset: &Path,
    current_exe: &Path,
    host: HostInfo<'_>,
) -> Result<PathBuf, InstallError> {
    let work_dir = WorkDir::create().map_err(|error| InstallError::Failed(error.to_string()))?;
    let target_writable = current_exe.parent().is_some_and(is_dir_writable);
    let plan = plan_install(
        asset,
        current_exe,
        &work_dir.0,
        target_writable,
        &SystemTools::detect(),
        host,
    )?;
    execute(&plan, &work_dir.0)
}

/// v0.2.5 güncelleyicisi yeni sürümü eski `~/.local/bin/nocturne` yoluna kurar;
/// o zaman eski `.desktop` girdisi yeni app_id ile eşleşmez. Bu durumda ikiliyi
/// bir kez `nocturne-deezer` adına taşır, eski adı ona bağlar ve masaüstü
/// girdisiyle simgeyi gömülü kopyalardan yazar. Taşıma yapıldıysa `true`.
pub fn migrate_legacy_user_install(
    current_exe: &Path,
    home: &Path,
    icon: &[u8],
) -> std::io::Result<bool> {
    let bin = user_bin_dir(home);
    let legacy = bin.join(LEGACY_NAME);
    let target = bin.join(APP_NAME);
    let is_legacy_file = current_exe == legacy
        && fs::symlink_metadata(&legacy).is_ok_and(|metadata| metadata.is_file());
    if !is_legacy_file || fs::symlink_metadata(&target).is_ok() {
        return Ok(false);
    }
    replace_atomically(&legacy, &target)?;
    replace_with_symlink(Path::new(APP_NAME), &legacy)?;
    install_user_desktop_entry(
        &UserDesktopDirs::for_home(home),
        Some(DESKTOP_ENTRY.as_bytes()),
        Some(icon),
    )?;
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEB: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-deezer_9.9.9_amd64.deb";
    const RPM: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-deezer-9.9.9-1.x86_64.rpm";
    const TAR: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-linux-x86_64.tar.gz";
    const WORK: &str = "/tmp/work";
    const HOME: &str = "/home/u";
    const LOCAL_EXE: &str = "/home/u/.local/bin/nocturne-deezer";
    const LEGACY_LOCAL_EXE: &str = "/home/u/.local/bin/nocturne";
    const PACKAGED: &str = "/usr/bin/nocturne-deezer";

    fn all_tools() -> SystemTools {
        SystemTools {
            pkexec: Some("/usr/bin/pkexec".into()),
            apt_get: Some("/usr/bin/apt-get".into()),
            dnf: Some("/usr/bin/dnf".into()),
            rpm: Some("/usr/bin/rpm".into()),
            tar: Some("/usr/bin/tar".into()),
        }
    }

    fn host() -> HostInfo<'static> {
        HostInfo {
            home: Some(Path::new(HOME)),
            atomic: false,
        }
    }

    fn plan_on(
        asset: &str,
        exe: &str,
        writable: bool,
        tools: &SystemTools,
        host: HostInfo<'_>,
    ) -> Result<InstallPlan, InstallError> {
        plan_install(
            Path::new(asset),
            Path::new(exe),
            Path::new(WORK),
            writable,
            tools,
            host,
        )
    }

    fn plan(
        asset: &str,
        exe: &str,
        writable: bool,
        tools: &SystemTools,
    ) -> Result<InstallPlan, InstallError> {
        plan_on(asset, exe, writable, tools, host())
    }

    fn extract_command() -> CommandSpec {
        CommandSpec::new(
            Path::new("/usr/bin/tar"),
            [
                "-xzf",
                TAR,
                "-C",
                WORK,
                "--no-same-owner",
                "--wildcards",
                "nocturne-linux-x86_64/nocturne*",
            ],
            false,
        )
    }

    fn pkexec(args: &[&str]) -> CommandSpec {
        CommandSpec::new(Path::new("/usr/bin/pkexec"), args, true)
    }

    fn package_plan(args: &[&str]) -> InstallPlan {
        InstallPlan::Package {
            command: pkexec(args),
            restart_path: PACKAGED.into(),
        }
    }

    #[test]
    fn recognizes_only_installable_asset_names() {
        for (name, expected) in [
            (DEB, Some(AssetFormat::Deb)),
            (RPM, Some(AssetFormat::Rpm)),
            (TAR, Some(AssetFormat::TarGz)),
            ("/d/NOCTURNE.DEB", Some(AssetFormat::Deb)),
            ("/d/Nocturne.AppImage", None),
            ("/d/nocturne.tar.xz", None),
            ("/d/nocturne.gz", None),
        ] {
            assert_eq!(AssetFormat::from_path(Path::new(name)), expected, "{name}");
        }
    }

    #[test]
    fn deb_is_installed_with_apt_get_through_pkexec() {
        // Çalışan ikili nerede olursa olsun paket kendi yolundan yeniden başlar.
        assert_eq!(
            plan(DEB, LOCAL_EXE, true, &all_tools()),
            Ok(package_plan(&["/usr/bin/apt-get", "install", "-y", DEB]))
        );
    }

    #[test]
    fn rpm_prefers_dnf_and_falls_back_to_rpm_upgrade() {
        assert_eq!(
            plan(RPM, PACKAGED, false, &all_tools()),
            Ok(package_plan(&["/usr/bin/dnf", "install", "-y", RPM]))
        );
        let without_dnf = SystemTools {
            dnf: None,
            ..all_tools()
        };
        assert_eq!(
            plan(RPM, PACKAGED, false, &without_dnf),
            Ok(package_plan(&["/usr/bin/rpm", "-Uvh", RPM]))
        );
    }

    #[test]
    fn package_plans_report_missing_tools() {
        let none = SystemTools::default();
        assert_eq!(
            plan(DEB, LOCAL_EXE, true, &none),
            Err(InstallError::ToolMissing("apt-get"))
        );
        assert_eq!(
            plan(RPM, LOCAL_EXE, true, &none),
            Err(InstallError::ToolMissing("dnf / rpm"))
        );
        let without_pkexec = SystemTools {
            pkexec: None,
            ..all_tools()
        };
        for asset in [DEB, RPM] {
            assert_eq!(
                plan(asset, LOCAL_EXE, true, &without_pkexec),
                Err(InstallError::PkexecMissing),
                "{asset}"
            );
        }
        // Korumalı dizindeki arşiv kurulumu da pkexec ister.
        assert_eq!(
            plan(TAR, "/opt/nocturne/nocturne", false, &without_pkexec),
            Err(InstallError::PkexecMissing)
        );
    }

    #[test]
    fn rejects_unsupported_or_relative_assets() {
        for asset in [
            "/d/Nocturne.AppImage",
            "nocturne.deb",
            "-y.rpm",
            "a/b.tar.gz",
        ] {
            assert_eq!(
                plan(asset, LOCAL_EXE, true, &all_tools()),
                Err(InstallError::UnsupportedAsset),
                "{asset}"
            );
        }
    }

    #[test]
    fn writable_tarball_install_replaces_the_running_binary_without_pkexec() {
        let tools = SystemTools {
            pkexec: None,
            ..all_tools()
        };
        assert_eq!(
            plan(TAR, LOCAL_EXE, true, &tools),
            Ok(InstallPlan::Tarball {
                extract: extract_command(),
                new_binary: "/tmp/work/nocturne-linux-x86_64/nocturne-deezer".into(),
                target: LOCAL_EXE.into(),
                replacement: Replacement::Direct,
                legacy_link: None,
                desktop: Some(UserDesktopDirs::for_home(Path::new(HOME))),
            })
        );
    }

    #[test]
    fn legacy_local_install_moves_to_the_new_name() {
        let Ok(InstallPlan::Tarball {
            target,
            legacy_link,
            desktop,
            ..
        }) = plan(TAR, LEGACY_LOCAL_EXE, true, &all_tools())
        else {
            panic!("arşiv planı bekleniyordu");
        };
        assert_eq!(target, Path::new(LOCAL_EXE));
        assert_eq!(legacy_link.as_deref(), Some(Path::new(LEGACY_LOCAL_EXE)));
        assert_eq!(desktop, Some(UserDesktopDirs::for_home(Path::new(HOME))));
    }

    #[test]
    fn desktop_entry_is_refreshed_only_for_the_user_bin_dir() {
        for exe in [
            "/home/u/Apps/nocturne-linux-x86_64/nocturne-deezer",
            "/opt/nocturne/nocturne",
            "/usr/local/bin/nocturne-deezer",
            "/home/u/.local/bin/sub/nocturne",
        ] {
            let Ok(InstallPlan::Tarball {
                target,
                legacy_link,
                desktop,
                ..
            }) = plan(TAR, exe, true, &all_tools())
            else {
                panic!("arşiv planı bekleniyordu: {exe}");
            };
            assert_eq!(target, Path::new(exe));
            assert_eq!((legacy_link, desktop), (None, None), "{exe}");
        }
        // Ev dizini bilinmiyorsa yalnızca ikili değişir.
        let no_home = HostInfo {
            home: None,
            atomic: true,
        };
        let Ok(InstallPlan::Tarball { desktop, target, .. }) =
            plan_on(TAR, LEGACY_LOCAL_EXE, true, &all_tools(), no_home)
        else {
            panic!("arşiv planı bekleniyordu");
        };
        assert_eq!((target.as_path(), desktop), (Path::new(LEGACY_LOCAL_EXE), None));
    }

    #[test]
    fn atomic_systems_refuse_packages_but_accept_tarballs() {
        let atomic = HostInfo {
            atomic: true,
            ..host()
        };
        for asset in [DEB, RPM] {
            assert_eq!(
                plan_on(asset, PACKAGED, false, &all_tools(), atomic),
                Err(InstallError::ImmutableSystem),
                "{asset}"
            );
        }
        assert!(matches!(
            plan_on(TAR, LOCAL_EXE, true, &all_tools(), atomic),
            Ok(InstallPlan::Tarball { .. })
        ));
        // Katmanlanmış paket /usr altında: arşivle de değiştirilmez.
        assert_eq!(
            plan_on(TAR, PACKAGED, false, &all_tools(), atomic),
            Err(InstallError::ManagedBinary(PACKAGED.into()))
        );
    }

    #[test]
    fn detects_atomic_systems() {
        assert!(is_atomic_system(true, ""));
        assert!(is_atomic_system(false, "NAME=\"Kōon OS\"\nID=koon-os\n"));
        assert!(is_atomic_system(false, "ID=\"koon-os\"\n"));
        assert!(!is_atomic_system(false, "ID=fedora\nVARIANT_ID=workstation\n"));
        assert!(!is_atomic_system(false, "ID_LIKE=koon-os\nID=other\n"));
        assert!(!is_atomic_system(false, ""));
    }

    #[test]
    fn protected_tarball_install_passes_paths_as_arguments() {
        let exe = "/usr/local/bin/nocturne";
        let Ok(InstallPlan::Tarball {
            replacement,
            target,
            ..
        }) = plan(TAR, exe, false, &all_tools())
        else {
            panic!("arşiv planı bekleniyordu");
        };
        assert_eq!(target, Path::new(exe));
        assert_eq!(
            replacement,
            Replacement::Elevated(pkexec(&[
                "/bin/sh",
                "-c",
                ELEVATED_REPLACE_SCRIPT,
                "nocturne-update",
                "/tmp/work/nocturne-linux-x86_64/nocturne-deezer",
                exe,
            ]))
        );
    }

    #[test]
    fn tarball_never_overwrites_a_package_managed_binary() {
        for writable in [false, true] {
            assert_eq!(
                plan(TAR, PACKAGED, writable, &all_tools()),
                Err(InstallError::ManagedBinary(PACKAGED.into()))
            );
        }
    }

    #[test]
    fn pkexec_exit_codes_become_specific_errors() {
        assert_eq!(
            classify_failure(true, Some(126), "Request dismissed\n"),
            InstallError::Cancelled
        );
        assert_eq!(
            classify_failure(true, Some(127), "Not authorized\n\n"),
            InstallError::NotAuthorized("Not authorized".into())
        );
        // Yetkisiz komutta aynı kodlar sıradan hatadır.
        assert_eq!(
            classify_failure(false, Some(126), "tar: boom"),
            InstallError::Failed("tar: boom".into())
        );
        assert_eq!(
            classify_failure(
                true,
                Some(100),
                "E: Unmet dependencies.\nReading lists...\n"
            ),
            InstallError::Failed("E: Unmet dependencies.".into())
        );
        assert_eq!(
            classify_failure(true, Some(1), ""),
            InstallError::Failed("exit code 1".into())
        );
        let long = "x".repeat(1000);
        assert_eq!(
            classify_failure(true, None, &long),
            InstallError::Failed("x".repeat(ERROR_DETAIL_LIMIT))
        );
    }

    /// `binary` içeriğiyle sürüm arşivi düzeninde bir `.tar.gz` oluşturur
    /// (bkz. `installer/linux/package.sh`): eski ad sabit bağdır.
    fn make_tarball(root: &Path, binary: &[u8]) -> PathBuf {
        let source = root.join("source");
        let dir = source.join(TARBALL_DIR);
        fs::create_dir_all(&dir).unwrap();
        fs::write(dir.join(APP_NAME), binary).unwrap();
        fs::hard_link(dir.join(APP_NAME), dir.join(LEGACY_NAME)).unwrap();
        fs::write(dir.join(format!("{APP_NAME}.desktop")), DESKTOP_ENTRY).unwrap();
        fs::write(dir.join(format!("{APP_NAME}.png")), b"png").unwrap();
        fs::write(dir.join("install.sh"), b"#!/bin/sh\n").unwrap();
        let archive = root.join("nocturne-linux-x86_64.tar.gz");
        let status = Command::new("tar")
            .arg("-C")
            .arg(&source)
            .args(["--sort=name", "-czf"])
            .arg(&archive)
            .arg(TARBALL_DIR)
            .status()
            .unwrap();
        assert!(status.success());
        archive
    }

    /// Gerçek `tar` ile geçici dizinde uçtan uca kurulum; yetki gerektirmez.
    fn install_into_temp_dir(binary: &[u8]) -> (Result<PathBuf, InstallError>, Vec<u8>, usize) {
        let root = WorkDir::create().unwrap();
        let archive = make_tarball(&root.0, binary);
        let bin_dir = root.0.join("bin");
        fs::create_dir(&bin_dir).unwrap();
        let target = bin_dir.join("nocturne");
        fs::write(&target, b"old binary").unwrap();

        let result = install_asset_on(&archive, &target, HostInfo::default());
        if let Ok(path) = &result {
            assert_eq!(path, &target);
            let mode = fs::metadata(&target).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o755);
        }
        let leftover = fs::read_dir(&bin_dir).unwrap().count();
        (result, fs::read(&target).unwrap(), leftover)
    }

    #[test]
    fn tarball_install_swaps_in_the_new_binary() {
        let (result, installed, files) = install_into_temp_dir(b"\x7fELF new binary");
        assert!(result.is_ok(), "{result:?}");
        assert_eq!(installed, b"\x7fELF new binary");
        assert_eq!(files, 1, "geçici dosya kalmamalı");
    }

    #[test]
    fn invalid_archive_leaves_the_old_binary_untouched() {
        let (result, installed, files) = install_into_temp_dir(b"#!/bin/sh\n");
        assert!(matches!(result, Err(InstallError::Failed(_))), "{result:?}");
        assert_eq!(installed, b"old binary");
        assert_eq!(files, 1);
    }

    /// Sahte bir ev dizininde v0.2.5 tarzı `~/.local` kurulumu oluşturur.
    fn legacy_home(root: &Path) -> (PathBuf, PathBuf, UserDesktopDirs) {
        let home = root.join("home");
        let bin = user_bin_dir(&home);
        fs::create_dir_all(&bin).unwrap();
        let legacy = bin.join(LEGACY_NAME);
        fs::write(&legacy, b"\x7fELF old").unwrap();
        let dirs = UserDesktopDirs::for_home(&home);
        fs::create_dir_all(&dirs.applications).unwrap();
        fs::create_dir_all(&dirs.icons).unwrap();
        fs::write(
            dirs.applications.join("nocturne.desktop"),
            "[Desktop Entry]\nName=Nocturne\nExec=nocturne\n",
        )
        .unwrap();
        fs::write(dirs.icons.join("nocturne.png"), b"old png").unwrap();
        (home, legacy, dirs)
    }

    fn assert_migrated(home: &Path, dirs: &UserDesktopDirs, binary: &[u8], icon: &[u8]) {
        let bin = user_bin_dir(home);
        let new = bin.join(APP_NAME);
        assert_eq!(fs::read(&new).unwrap(), binary);
        assert_eq!(fs::metadata(&new).unwrap().permissions().mode() & 0o777, 0o755);
        assert_eq!(
            fs::read_link(bin.join(LEGACY_NAME)).unwrap(),
            Path::new(APP_NAME)
        );
        assert_eq!(fs::read_dir(&bin).unwrap().count(), 2, "geçici dosya kalmamalı");
        let entry = dirs.applications.join("nocturne-deezer.desktop");
        assert_eq!(fs::read_to_string(&entry).unwrap(), DESKTOP_ENTRY);
        assert_eq!(fs::read(dirs.icons.join("nocturne-deezer.png")).unwrap(), icon);
        assert!(!dirs.applications.join("nocturne.desktop").exists());
        assert!(!dirs.icons.join("nocturne.png").exists());
    }

    #[test]
    fn tarball_update_migrates_a_legacy_user_install() {
        let root = WorkDir::create().unwrap();
        let archive = make_tarball(&root.0, b"\x7fELF new");
        let (home, legacy, dirs) = legacy_home(&root.0);
        let host = HostInfo {
            home: Some(&home),
            atomic: true,
        };

        let result = install_asset_on(&archive, &legacy, host);
        assert_eq!(result, Ok(user_bin_dir(&home).join(APP_NAME)));
        assert_migrated(&home, &dirs, b"\x7fELF new", b"png");
    }

    #[test]
    fn startup_migration_runs_once_for_legacy_user_installs() {
        let root = WorkDir::create().unwrap();
        let (home, legacy, dirs) = legacy_home(&root.0);
        let elsewhere = root.0.join("nocturne");
        assert!(!migrate_legacy_user_install(&elsewhere, &home, b"icon").unwrap());

        assert!(migrate_legacy_user_install(&legacy, &home, b"icon").unwrap());
        assert_migrated(&home, &dirs, b"\x7fELF old", b"icon");
        // Eski ad artık bir bağ: ikinci çalıştırma bir şey yapmaz.
        assert!(!migrate_legacy_user_install(&legacy, &home, b"icon").unwrap());
    }

    #[test]
    fn elevated_script_replaces_the_target_and_cleans_up_on_failure() {
        let root = WorkDir::create().unwrap();
        // Boşluk ve kabuk karakterleri içeren yollar aynen kullanılmalı.
        let dir = root.0.join("a b $(x)");
        fs::create_dir(&dir).unwrap();
        let source = dir.join("new");
        let target = dir.join("nocturne");
        fs::write(&source, b"new").unwrap();
        fs::write(&target, b"old").unwrap();
        let run = |from: &Path| {
            Command::new("/bin/sh")
                .args(["-c", ELEVATED_REPLACE_SCRIPT, "nocturne-update"])
                .args([from, target.as_path()])
                .stderr(Stdio::null())
                .status()
                .unwrap()
        };

        assert!(!run(&dir.join("missing")).success());
        assert_eq!(fs::read(&target).unwrap(), b"old");

        assert!(run(&source).success());
        assert_eq!(fs::read(&target).unwrap(), b"new");
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    }
}
