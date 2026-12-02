//! Linux'ta medya oynatma için gereken GStreamer eklentilerini denetler ve
//! eksikleri dağıtımın paket yöneticisiyle (`pkexec` üzerinden) kurar.
//!
//! WebKitGTK ses ve videoyu GStreamer ile çözer; eklentiler eksikse Deezer web
//! oynatıcısı sessizce bozulur. [`probe_system`] ve [`install_missing`] engelleyici
//! işlerdir, yalnızca arka plan iş parçacığından çağrılır. Geri kalan her şey yan
//! etkisizdir ve sahte bir [`ElementProbe`] ile test edilir.

use std::ffi::OsString;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};

use crate::update_install::{self, CommandSpec, InstallError, SYSTEM_BIN_DIRS, WorkDir};

/// `gst-inspect-1.0` yoksa eklenti dosyaları bu dizinlerde aranır.
const PLUGIN_DIRS: [&str; 4] = [
    "/usr/lib64/gstreamer-1.0",
    "/usr/lib/gstreamer-1.0",
    "/usr/local/lib/gstreamer-1.0",
    "/usr/local/lib64/gstreamer-1.0",
];
/// Test ve QA için: virgülle ayrılmış öğe adları gerçek sistemde olsalar da eksik
/// sayılır (ör. `NOCTURNE_GST_MOCK_MISSING=avdec_aac,opusdec`).
const MOCK_MISSING_ENV: &str = "NOCTURNE_GST_MOCK_MISSING";
/// Dağıtım tanınmadığında gösterilen genel paket adları.
pub const GENERIC_PACKAGES: [&str; 5] = [
    "gst-plugins-base",
    "gst-plugins-good",
    "gst-plugins-bad",
    "gst-plugins-ugly",
    "gst-libav",
];

/// Bir GStreamer öğesi ve onu sağlayan eklenti dosyası.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Element {
    pub name: &'static str,
    pub plugin_file: &'static str,
}

/// Adaylardan herhangi biri bulunursa karşılanan gereksinim.
#[derive(Debug, PartialEq, Eq)]
pub struct Requirement {
    pub candidates: &'static [Element],
    /// Kullanıcıya gösterilen genel paket adı.
    pub provider: &'static str,
}

impl Requirement {
    /// "mpg123audiodec / avdec_mp3" gibi kısa etiket.
    pub fn label(&self) -> String {
        self.candidates
            .iter()
            .map(|element| element.name)
            .collect::<Vec<_>>()
            .join(" / ")
    }
}

const fn element(name: &'static str, plugin_file: &'static str) -> Element {
    Element { name, plugin_file }
}

pub static REQUIREMENTS: [Requirement; 6] = [
    Requirement {
        candidates: &[element("playbin", "libgstplayback.so")],
        provider: "gst-plugins-base",
    },
    Requirement {
        candidates: &[element("autoaudiosink", "libgstautodetect.so")],
        provider: "gst-plugins-good",
    },
    Requirement {
        candidates: &[element("audioconvert", "libgstaudioconvert.so")],
        provider: "gst-plugins-base",
    },
    Requirement {
        candidates: &[element("opusdec", "libgstopus.so")],
        provider: "gst-plugins-base",
    },
    Requirement {
        // mpg123 eski sürümlerde -ugly, 1.18'den beri -good içinde.
        candidates: &[
            element("mpg123audiodec", "libgstmpg123.so"),
            element("avdec_mp3", "libgstlibav.so"),
        ],
        provider: "gst-plugins-ugly / gst-libav",
    },
    Requirement {
        candidates: &[element("avdec_aac", "libgstlibav.so")],
        provider: "gst-libav",
    },
];

/// Bir öğenin sistemde olup olmadığını söyler; testlerde sahtesi verilir.
pub trait ElementProbe {
    fn has_element(&self, element: &Element) -> bool;
}

/// Karşılanmayan gereksinimleri tanım sırasıyla döndürür.
pub fn evaluate(probe: &dyn ElementProbe) -> Vec<&'static Requirement> {
    REQUIREMENTS
        .iter()
        .filter(|requirement| {
            !requirement
                .candidates
                .iter()
                .any(|candidate| probe.has_element(candidate))
        })
        .collect()
}

/// Eklenti dizinlerinde `.so` dosyasını arar.
struct PluginDirProbe {
    dirs: Vec<PathBuf>,
}

impl PluginDirProbe {
    fn system() -> Self {
        let mut dirs: Vec<PathBuf> = Vec::new();
        // GStreamer'ın kendi yol değişkenleri önce gelir.
        for var in ["GST_PLUGIN_SYSTEM_PATH_1_0", "GST_PLUGIN_PATH_1_0"] {
            if let Some(value) = std::env::var_os(var) {
                dirs.extend(std::env::split_paths(&value));
            }
        }
        // Debian/Ubuntu çok mimarili dizin, ör. /usr/lib/x86_64-linux-gnu.
        dirs.push(PathBuf::from(format!(
            "/usr/lib/{}-linux-gnu/gstreamer-1.0",
            std::env::consts::ARCH
        )));
        dirs.extend(PLUGIN_DIRS.iter().map(PathBuf::from));
        Self { dirs }
    }
}

impl ElementProbe for PluginDirProbe {
    fn has_element(&self, element: &Element) -> bool {
        self.dirs
            .iter()
            .any(|dir| dir.join(element.plugin_file).is_file())
    }
}

/// `gst-inspect-1.0 --exists` ile sorar. Debian'da araç ayrı pakettedir
/// (`gstreamer1.0-tools`); kesin yanıt alınamazsa dosya denetimine düşer.
struct GstInspectProbe {
    program: PathBuf,
    fallback: PluginDirProbe,
}

impl ElementProbe for GstInspectProbe {
    fn has_element(&self, element: &Element) -> bool {
        let status = Command::new(&self.program)
            .args(["--exists", element.name])
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .status();
        match status.map(|status| status.code()) {
            Ok(Some(0)) => true,
            Ok(Some(1)) => false,
            // Çökme, sinyal ya da başlatma hatası: kanıt değil.
            _ => self.fallback.has_element(element),
        }
    }
}

/// Gerçek denetimin üzerine, ortam değişkeniyle verilen öğeleri eksik sayar.
struct MaskedProbe<P> {
    inner: P,
    hidden: Vec<String>,
}

impl<P: ElementProbe> ElementProbe for MaskedProbe<P> {
    fn has_element(&self, element: &Element) -> bool {
        !self.hidden.iter().any(|name| name == element.name) && self.inner.has_element(element)
    }
}

fn find_system_binary(name: &str, exists: &dyn Fn(&Path) -> bool) -> Option<PathBuf> {
    SYSTEM_BIN_DIRS
        .iter()
        .map(|dir| Path::new(dir).join(name))
        .find(|path| exists(path))
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PackageManager {
    Apt,
    Dnf,
    Pacman,
    Zypper,
}

impl PackageManager {
    pub fn binary_name(self) -> &'static str {
        match self {
            Self::Apt => "apt-get",
            Self::Dnf => "dnf",
            Self::Pacman => "pacman",
            Self::Zypper => "zypper",
        }
    }

    pub fn install_flags(self) -> &'static [&'static str] {
        match self {
            Self::Apt | Self::Dnf => &["install", "-y"],
            Self::Pacman => &["-S", "--needed", "--noconfirm"],
            // zypper genel seçenekleri komuttan önce alır.
            Self::Zypper => &["--non-interactive", "install"],
        }
    }

    pub fn packages(self) -> &'static [&'static str] {
        match self {
            Self::Apt => &[
                "gstreamer1.0-plugins-base",
                "gstreamer1.0-plugins-good",
                "gstreamer1.0-plugins-bad",
                "gstreamer1.0-plugins-ugly",
                "gstreamer1.0-libav",
            ],
            Self::Dnf => &[
                "gstreamer1-plugins-base",
                "gstreamer1-plugins-good",
                "gstreamer1-plugins-bad-free",
                "gstreamer1-plugins-ugly-free",
                "gstreamer1-libav",
            ],
            Self::Pacman => &[
                "gst-plugins-base",
                "gst-plugins-good",
                "gst-plugins-bad",
                "gst-plugins-ugly",
                "gst-libav",
            ],
            Self::Zypper => &[
                "gstreamer-plugins-base",
                "gstreamer-plugins-good",
                "gstreamer-plugins-bad",
                "gstreamer-plugins-ugly",
                "gstreamer-plugins-libav",
            ],
        }
    }

    /// `os-release` içindeki tek bir `ID` / `ID_LIKE` değerini eşler.
    fn from_os_id(id: &str) -> Option<Self> {
        match id {
            "debian" | "ubuntu" | "pika" | "linuxmint" | "pop" | "elementary" | "zorin"
            | "neon" | "raspbian" | "kali" => Some(Self::Apt),
            "fedora" | "nobara" | "ultramarine" => Some(Self::Dnf),
            "arch" | "cachyos" | "manjaro" | "endeavouros" | "garuda" | "artix" => {
                Some(Self::Pacman)
            }
            "suse" | "sles" => Some(Self::Zypper),
            id if id.starts_with("opensuse") => Some(Self::Zypper),
            _ => None,
        }
    }
}

fn os_release_value<'a>(contents: &'a str, key: &str) -> Option<&'a str> {
    contents.lines().find_map(|line| {
        let (name, value) = line.trim().split_once('=')?;
        (name == key).then(|| value.trim().trim_matches(|c| c == '"' || c == '\''))
    })
}

/// Dağıtım ailesini `ID`, sonra `ID_LIKE` sırasıyla belirler.
pub fn manager_from_os_release(contents: &str) -> Option<PackageManager> {
    let id = os_release_value(contents, "ID").unwrap_or_default();
    let like = os_release_value(contents, "ID_LIKE").unwrap_or_default();
    std::iter::once(id)
        .chain(like.split_whitespace())
        .map(str::to_ascii_lowercase)
        .find_map(|id| PackageManager::from_os_id(&id))
}

/// Paket yöneticisi ve tam yolu. Dağıtım tanınmazsa ya da beklenen araç sistem
/// dizinlerinde yoksa `None`: yanlış bir kurulum komutu önerilmez.
pub fn detect_package_manager(
    os_release: &str,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<(PackageManager, PathBuf)> {
    let manager = manager_from_os_release(os_release)?;
    let path = find_system_binary(manager.binary_name(), exists)?;
    Some((manager, path))
}

/// `pkexec <pm> <bayraklar> <paketler...>`; paket adları sabittir, kullanıcı
/// girdisi komuta karışmaz.
pub fn build_install_command(
    manager: PackageManager,
    manager_path: &Path,
    pkexec: &Path,
) -> CommandSpec {
    let mut args: Vec<OsString> = vec![manager_path.into()];
    args.extend(manager.install_flags().iter().map(OsString::from));
    args.extend(manager.packages().iter().map(OsString::from));
    CommandSpec::new(pkexec, args, true)
}

/// Denetim sonucu ve (varsa) tek tıkla kurulum komutu.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DepsReport {
    pub missing: Vec<&'static Requirement>,
    pub manager: Option<PackageManager>,
    /// `None`: dağıtım tanınmadı ya da `pkexec` yok; elle kurulum ipucu gösterilir.
    pub install_command: Option<CommandSpec>,
}

impl DepsReport {
    pub fn build(
        missing: Vec<&'static Requirement>,
        detected: Option<(PackageManager, PathBuf)>,
        pkexec: Option<&Path>,
    ) -> Self {
        let manager = detected.as_ref().map(|(manager, _)| *manager);
        let install_command = match (&detected, pkexec) {
            (Some((manager, path)), Some(pkexec)) => {
                Some(build_install_command(*manager, path, pkexec))
            }
            _ => None,
        };
        Self {
            missing,
            manager,
            install_command,
        }
    }

    pub fn is_satisfied(&self) -> bool {
        self.missing.is_empty()
    }

    /// "playbin, avdec_aac (gst-libav)" gibi kısa liste.
    pub fn missing_summary(&self) -> String {
        self.missing
            .iter()
            .map(|requirement| format!("{} ({})", requirement.label(), requirement.provider))
            .collect::<Vec<_>>()
            .join(", ")
    }

    /// Kurulum düğmesi sunulamadığında gösterilen elle kurulum yönergesi.
    pub fn manual_hint(&self) -> String {
        match self.manager {
            Some(manager) => format!(
                "sudo {} {} {}",
                manager.binary_name(),
                manager.install_flags().join(" "),
                manager.packages().join(" ")
            ),
            None => GENERIC_PACKAGES.join(", "),
        }
    }
}

/// Sistemi denetler. `gst-inspect-1.0` çalıştırdığı için engelleyicidir.
pub fn probe_system() -> DepsReport {
    let exists = |path: &Path| path.is_file();
    let fallback = PluginDirProbe::system();
    let base: Box<dyn ElementProbe> = match find_system_binary("gst-inspect-1.0", &exists) {
        Some(program) => Box::new(GstInspectProbe { program, fallback }),
        None => Box::new(fallback),
    };
    let hidden: Vec<String> = std::env::var(MOCK_MISSING_ENV)
        .unwrap_or_default()
        .split(',')
        .map(|name| name.trim().to_string())
        .filter(|name| !name.is_empty())
        .collect();
    let missing = evaluate(&MaskedProbe {
        inner: base,
        hidden,
    });
    let os_release = fs::read_to_string("/etc/os-release")
        .or_else(|_| fs::read_to_string("/usr/lib/os-release"))
        .unwrap_or_default();
    let detected = detect_package_manager(&os_release, &exists);
    let pkexec = find_system_binary("pkexec", &exists);
    DepsReport::build(missing, detected, pkexec.as_deref())
}

impl<P: ElementProbe + ?Sized> ElementProbe for Box<P> {
    fn has_element(&self, element: &Element) -> bool {
        (**self).has_element(element)
    }
}

/// Kurulum komutunu çalıştırır. Parola penceresini beklediği için yalnızca arka
/// plan iş parçacığından çağrılır.
pub fn install_missing(command: &CommandSpec) -> Result<(), InstallError> {
    let work_dir = WorkDir::create_named("nocturne-deps")
        .map_err(|error| InstallError::Failed(error.to_string()))?;
    update_install::run_command(command, &work_dir.path().join("install.log"))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    /// Yalnızca verilen öğeleri "kurulu" sayan sahte denetim.
    struct MockProbe(HashSet<&'static str>);

    impl MockProbe {
        fn with(names: &[&'static str]) -> Self {
            Self(names.iter().copied().collect())
        }

        fn everything() -> Self {
            Self::with(&[
                "playbin",
                "autoaudiosink",
                "audioconvert",
                "opusdec",
                "mpg123audiodec",
                "avdec_mp3",
                "avdec_aac",
            ])
        }

        fn without(names: &[&str]) -> Self {
            let mut probe = Self::everything();
            probe.0.retain(|name| !names.contains(name));
            probe
        }
    }

    impl ElementProbe for MockProbe {
        fn has_element(&self, element: &Element) -> bool {
            self.0.contains(element.name)
        }
    }

    fn os_release(id: &str, like: Option<&str>) -> String {
        let mut contents = format!("NAME=\"Test\"\nID={id}\n");
        if let Some(like) = like {
            contents.push_str(&format!("ID_LIKE=\"{like}\"\n"));
        }
        contents
    }

    fn all_binaries(_: &Path) -> bool {
        true
    }

    fn missing_labels(missing: &[&Requirement]) -> Vec<String> {
        missing
            .iter()
            .map(|requirement| requirement.label())
            .collect()
    }

    #[test]
    fn detects_debian_family() {
        for (id, like) in [
            ("ubuntu", Some("debian")),
            ("debian", None),
            ("pika", Some("debian")),
            ("linuxmint", Some("ubuntu debian")),
        ] {
            assert_eq!(
                manager_from_os_release(&os_release(id, like)),
                Some(PackageManager::Apt),
                "{id}"
            );
        }
    }

    #[test]
    fn detects_fedora_arch_and_opensuse_families() {
        for (id, like, expected) in [
            ("fedora", None, PackageManager::Dnf),
            ("nobara", Some("fedora"), PackageManager::Dnf),
            ("arch", None, PackageManager::Pacman),
            ("cachyos", Some("arch"), PackageManager::Pacman),
            (
                "opensuse-tumbleweed",
                Some("opensuse suse"),
                PackageManager::Zypper,
            ),
            (
                "opensuse-leap",
                Some("suse opensuse"),
                PackageManager::Zypper,
            ),
        ] {
            assert_eq!(
                manager_from_os_release(&os_release(id, like)),
                Some(expected),
                "{id}"
            );
        }
    }

    #[test]
    fn id_like_is_used_for_unknown_derivatives() {
        assert_eq!(
            manager_from_os_release(&os_release("my-spin", Some("rhel fedora"))),
            Some(PackageManager::Dnf)
        );
        // Tırnaklı ve büyük harfli değerler de okunur.
        assert_eq!(
            manager_from_os_release("ID=\"Ubuntu\"\n"),
            Some(PackageManager::Apt)
        );
    }

    #[test]
    fn unknown_distro_offers_no_install_command() {
        for contents in [
            os_release("gentoo", None),
            os_release("nixos", None),
            String::new(),
        ] {
            assert_eq!(manager_from_os_release(&contents), None, "{contents}");
            assert_eq!(detect_package_manager(&contents, &all_binaries), None);
            let report = DepsReport::build(
                evaluate(&MockProbe::with(&[])),
                detect_package_manager(&contents, &all_binaries),
                Some(Path::new("/usr/bin/pkexec")),
            );
            assert_eq!(report.install_command, None);
            assert_eq!(
                report.manual_hint(),
                "gst-plugins-base, gst-plugins-good, gst-plugins-bad, gst-plugins-ugly, gst-libav"
            );
        }
    }

    #[test]
    fn known_distro_without_its_tool_offers_no_install_command() {
        let only_dnf = |path: &Path| path == Path::new("/usr/bin/dnf");
        assert_eq!(
            detect_package_manager(&os_release("ubuntu", Some("debian")), &only_dnf),
            None
        );
        assert_eq!(
            detect_package_manager(&os_release("fedora", None), &only_dnf),
            Some((PackageManager::Dnf, PathBuf::from("/usr/bin/dnf")))
        );
    }

    fn command_for(id: &str, like: Option<&str>) -> CommandSpec {
        let report = DepsReport::build(
            Vec::new(),
            detect_package_manager(&os_release(id, like), &all_binaries),
            Some(Path::new("/usr/bin/pkexec")),
        );
        report.install_command.expect("komut bekleniyordu")
    }

    fn pkexec(args: &[&str]) -> CommandSpec {
        CommandSpec::new(Path::new("/usr/bin/pkexec"), args, true)
    }

    #[test]
    fn apt_command_installs_exact_packages() {
        let expected = pkexec(&[
            "/usr/bin/apt-get",
            "install",
            "-y",
            "gstreamer1.0-plugins-base",
            "gstreamer1.0-plugins-good",
            "gstreamer1.0-plugins-bad",
            "gstreamer1.0-plugins-ugly",
            "gstreamer1.0-libav",
        ]);
        for (id, like) in [("ubuntu", Some("debian")), ("debian", None), ("pika", None)] {
            assert_eq!(command_for(id, like), expected, "{id}");
        }
    }

    #[test]
    fn dnf_command_installs_exact_packages() {
        assert_eq!(
            command_for("fedora", None),
            pkexec(&[
                "/usr/bin/dnf",
                "install",
                "-y",
                "gstreamer1-plugins-base",
                "gstreamer1-plugins-good",
                "gstreamer1-plugins-bad-free",
                "gstreamer1-plugins-ugly-free",
                "gstreamer1-libav",
            ])
        );
    }

    #[test]
    fn pacman_command_installs_exact_packages() {
        let expected = pkexec(&[
            "/usr/bin/pacman",
            "-S",
            "--needed",
            "--noconfirm",
            "gst-plugins-base",
            "gst-plugins-good",
            "gst-plugins-bad",
            "gst-plugins-ugly",
            "gst-libav",
        ]);
        assert_eq!(command_for("arch", None), expected);
        assert_eq!(command_for("cachyos", Some("arch")), expected);
    }

    #[test]
    fn zypper_command_installs_exact_packages() {
        assert_eq!(
            command_for("opensuse-tumbleweed", Some("opensuse suse")),
            pkexec(&[
                "/usr/bin/zypper",
                "--non-interactive",
                "install",
                "gstreamer-plugins-base",
                "gstreamer-plugins-good",
                "gstreamer-plugins-bad",
                "gstreamer-plugins-ugly",
                "gstreamer-plugins-libav",
            ])
        );
    }

    #[test]
    fn missing_pkexec_falls_back_to_manual_hint() {
        let report = DepsReport::build(
            evaluate(&MockProbe::without(&["avdec_aac"])),
            detect_package_manager(&os_release("arch", None), &all_binaries),
            None,
        );
        assert_eq!(report.manager, Some(PackageManager::Pacman));
        assert_eq!(report.install_command, None);
        assert_eq!(
            report.manual_hint(),
            "sudo pacman -S --needed --noconfirm gst-plugins-base gst-plugins-good \
             gst-plugins-bad gst-plugins-ugly gst-libav"
        );
    }

    #[test]
    fn complete_system_is_satisfied() {
        let report = DepsReport::build(evaluate(&MockProbe::everything()), None, None);
        assert!(report.is_satisfied());
        assert_eq!(report.missing_summary(), "");
    }

    #[test]
    fn one_mp3_decoder_is_enough() {
        assert!(evaluate(&MockProbe::without(&["mpg123audiodec"])).is_empty());
        assert!(evaluate(&MockProbe::without(&["avdec_mp3"])).is_empty());
    }

    #[test]
    fn missing_libav_is_reported() {
        // gst-libav yok: AAC çözücü eksik; MP3 için mpg123 yeterli.
        let missing = evaluate(&MockProbe::without(&["avdec_aac", "avdec_mp3"]));
        assert_eq!(missing_labels(&missing), ["avdec_aac"]);
        let report = DepsReport::build(missing, None, None);
        assert_eq!(report.missing_summary(), "avdec_aac (gst-libav)");
    }

    #[test]
    fn missing_ugly_and_libav_leaves_no_mp3_decoder() {
        let missing = evaluate(&MockProbe::without(&[
            "mpg123audiodec",
            "avdec_mp3",
            "avdec_aac",
        ]));
        assert_eq!(
            missing_labels(&missing),
            ["mpg123audiodec / avdec_mp3", "avdec_aac"]
        );
    }

    #[test]
    fn empty_system_misses_every_requirement() {
        let missing = evaluate(&MockProbe::with(&[]));
        assert_eq!(missing.len(), REQUIREMENTS.len());
    }

    #[test]
    fn mask_hides_present_elements() {
        let masked = MaskedProbe {
            inner: MockProbe::everything(),
            hidden: vec!["opusdec".to_string()],
        };
        assert_eq!(missing_labels(&evaluate(&masked)), ["opusdec"]);
    }

    #[test]
    fn plugin_dir_probe_finds_shared_objects() {
        let dir = WorkDir::create_named("nocturne-deps-test").unwrap();
        for file in ["libgstplayback.so", "libgstlibav.so"] {
            fs::write(dir.path().join(file), b"").unwrap();
        }
        let probe = PluginDirProbe {
            dirs: vec![PathBuf::from("/nonexistent"), dir.path().to_path_buf()],
        };
        assert_eq!(
            missing_labels(&evaluate(&probe)),
            ["autoaudiosink", "audioconvert", "opusdec"]
        );
    }
}
