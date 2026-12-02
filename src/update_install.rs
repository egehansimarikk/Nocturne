//! İndirilen Linux sürüm dosyasını kurar (`.deb`, `.rpm`, `.tar.gz`).
//!
//! [`plan_install`] yan etkisizdir: hangi komutların çalışacağına karar verir.
//! [`execute`] planı arka plan iş parçacığında uygular.

use std::ffi::OsString;
use std::fs;
use std::io::{ErrorKind, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

/// `.deb` ve `.rpm` paketlerinin ikiliyi kurduğu yer (bkz. `installer/linux/package.sh`).
const PACKAGED_BINARY: &str = "/usr/bin/nocturne";
/// `.tar.gz` içindeki ikilinin göreli yolu (bkz. `installer/linux/package.sh`).
const TARBALL_BINARY: &str = "nocturne-linux-x86_64/nocturne";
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
        let find = |name: &str| {
            SYSTEM_BIN_DIRS
                .iter()
                .map(|dir| Path::new(dir).join(name))
                .find(|path| path.is_file())
        };
        Self {
            pkexec: find("pkexec"),
            apt_get: find("apt-get"),
            dnf: find("dnf"),
            rpm: find("rpm"),
            tar: find("tar"),
        }
    }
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
) -> Result<InstallPlan, InstallError> {
    let format = AssetFormat::from_path(asset).ok_or(InstallError::UnsupportedAsset)?;
    // apt-get, "/" içermeyen bir değeri dosya yolu değil paket adı sayar; göreli
    // yollar ayrıca "-" ile başlayıp seçenek gibi okunabilir.
    if !asset.is_absolute() {
        return Err(InstallError::UnsupportedAsset);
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
            let new_binary = work_dir.join(TARBALL_BINARY);
            let extract = CommandSpec::new(
                tar,
                [
                    OsString::from("-xzf"),
                    asset.into(),
                    "-C".into(),
                    work_dir.into(),
                    "--no-same-owner".into(),
                    // Yalnızca ikili açılır; arşivdeki diğer girdiler yazılmaz.
                    TARBALL_BINARY.into(),
                ],
                false,
            );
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
                        current_exe.into(),
                    ],
                    true,
                ))
            };
            Ok(InstallPlan::Tarball {
                extract,
                new_binary,
                target: current_exe.to_path_buf(),
                replacement,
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
    use std::io::Read;

    let invalid = || InstallError::Failed(format!("invalid binary in archive: {TARBALL_BINARY}"));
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

/// Yeni ikiliyi hedefin dizinine kopyalayıp `rename` ile yerine alır. Aynı dosya
/// sisteminde `rename` atomiktir; çalışan ikilinin üzerine yazmak da güvenlidir.
fn replace_atomically(source: &Path, target: &Path) -> std::io::Result<()> {
    let mut staged_name = target.as_os_str().to_owned();
    staged_name.push(format!(".update-{}", std::process::id()));
    let staged = PathBuf::from(staged_name);
    let result = (|| {
        let mut input = fs::File::open(source)?;
        let mut output = fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o755)
            .open(&staged)?;
        std::io::copy(&mut input, &mut output)?;
        output.flush()?;
        // `mode` umask'ten etkilenir.
        output.set_permissions(fs::Permissions::from_mode(0o755))?;
        output.sync_all()?;
        drop(output);
        fs::rename(&staged, target)
    })();
    if result.is_err() {
        let _ = fs::remove_file(&staged);
    }
    result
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
        } => {
            run_command(extract, &log_path)?;
            verify_binary(new_binary)?;
            match replacement {
                Replacement::Direct => replace_atomically(new_binary, target)
                    .map_err(|error| InstallError::Failed(error.to_string()))?,
                Replacement::Elevated(command) => run_command(command, &log_path)?,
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
    let work_dir = WorkDir::create().map_err(|error| InstallError::Failed(error.to_string()))?;
    let target_writable = current_exe.parent().is_some_and(is_dir_writable);
    let plan = plan_install(
        asset,
        current_exe,
        &work_dir.0,
        target_writable,
        &SystemTools::detect(),
    )?;
    execute(&plan, &work_dir.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    const DEB: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-deezer_9.9.9_amd64.deb";
    const RPM: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-deezer-9.9.9-1.x86_64.rpm";
    const TAR: &str = "/home/u/Downloads/Nocturne-v9.9.9-nocturne-linux-x86_64.tar.gz";
    const WORK: &str = "/tmp/work";
    const LOCAL_EXE: &str = "/home/u/.local/bin/nocturne";

    fn all_tools() -> SystemTools {
        SystemTools {
            pkexec: Some("/usr/bin/pkexec".into()),
            apt_get: Some("/usr/bin/apt-get".into()),
            dnf: Some("/usr/bin/dnf".into()),
            rpm: Some("/usr/bin/rpm".into()),
            tar: Some("/usr/bin/tar".into()),
        }
    }

    fn plan(
        asset: &str,
        exe: &str,
        writable: bool,
        tools: &SystemTools,
    ) -> Result<InstallPlan, InstallError> {
        plan_install(
            Path::new(asset),
            Path::new(exe),
            Path::new(WORK),
            writable,
            tools,
        )
    }

    fn pkexec(args: &[&str]) -> CommandSpec {
        CommandSpec::new(Path::new("/usr/bin/pkexec"), args, true)
    }

    fn package_plan(args: &[&str]) -> InstallPlan {
        InstallPlan::Package {
            command: pkexec(args),
            restart_path: "/usr/bin/nocturne".into(),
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
            plan(RPM, "/usr/bin/nocturne", false, &all_tools()),
            Ok(package_plan(&["/usr/bin/dnf", "install", "-y", RPM]))
        );
        let without_dnf = SystemTools {
            dnf: None,
            ..all_tools()
        };
        assert_eq!(
            plan(RPM, "/usr/bin/nocturne", false, &without_dnf),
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
                extract: CommandSpec::new(
                    Path::new("/usr/bin/tar"),
                    [
                        "-xzf",
                        TAR,
                        "-C",
                        WORK,
                        "--no-same-owner",
                        "nocturne-linux-x86_64/nocturne",
                    ],
                    false,
                ),
                new_binary: "/tmp/work/nocturne-linux-x86_64/nocturne".into(),
                target: LOCAL_EXE.into(),
                replacement: Replacement::Direct,
            })
        );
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
                "/tmp/work/nocturne-linux-x86_64/nocturne",
                exe,
            ]))
        );
    }

    #[test]
    fn tarball_never_overwrites_a_package_managed_binary() {
        for writable in [false, true] {
            assert_eq!(
                plan(TAR, "/usr/bin/nocturne", writable, &all_tools()),
                Err(InstallError::ManagedBinary("/usr/bin/nocturne".into()))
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

    /// `binary` içeriğiyle sürüm arşivi düzeninde bir `.tar.gz` oluşturur.
    fn make_tarball(root: &Path, binary: &[u8]) -> PathBuf {
        let source = root.join("source");
        fs::create_dir_all(source.join("nocturne-linux-x86_64")).unwrap();
        fs::write(source.join(TARBALL_BINARY), binary).unwrap();
        let archive = root.join("nocturne-linux-x86_64.tar.gz");
        let status = Command::new("tar")
            .arg("-C")
            .arg(&source)
            .arg("-czf")
            .arg(&archive)
            .arg("nocturne-linux-x86_64")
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

        let result = install_asset(&archive, &target);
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
