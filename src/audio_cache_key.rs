//! Ses önbelleğinin kurulum başına rastgele anahtarı.
//!
//! Önce işletim sisteminin kasasında tutulur: Linux'ta Secret Service (GNOME
//! Keyring, KWallet), Windows'ta DPAPI ile kullanıcı hesabına bağlı bir dosya.
//! Kasa yoksa yapılandırma dizininde yalnızca kullanıcının okuyabildiği (`0600`;
//! Windows'ta kullanıcı profilinin erişim listesi) bir dosyaya yazılır.
//!
//! Önbellekte girdi varken onların anahtarına ulaşılamıyorsa (ör. anahtarlık bu
//! oturumda açılmadı) yeni anahtar üretilmez: girdiler silinmesin diye önbellek
//! o oturum boyunca kapalı kalır.

#[cfg(target_os = "linux")]
use std::collections::HashMap;
use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use chacha20poly1305::aead::OsRng;
use chacha20poly1305::aead::rand_core::RngCore;
use md5::{Digest, Md5};
#[cfg(target_os = "linux")]
use secret_service::EncryptionType;
#[cfg(target_os = "linux")]
use secret_service::blocking::SecretService;

#[cfg(target_os = "linux")]
const LABEL: &str = "Nocturne audio cache key";

#[derive(Clone, PartialEq, Eq)]
pub struct CacheKey([u8; 32]);

impl CacheKey {
    pub fn new(bytes: [u8; 32]) -> Self {
        Self(bytes)
    }

    fn generate() -> Self {
        let mut bytes = [0u8; 32];
        OsRng.fill_bytes(&mut bytes);
        Self(bytes)
    }

    pub fn bytes(&self) -> &[u8; 32] {
        &self.0
    }

    /// Anahtarın hangi girdilere ait olduğunu anlamak için parmak izi.
    pub fn id(&self) -> String {
        Md5::digest(self.0)
            .iter()
            .map(|byte| format!("{byte:02x}"))
            .collect()
    }
}

/// Anahtarın saklandığı sistem kasası.
trait Keyring {
    fn load(&self) -> Result<Option<CacheKey>, String>;
    fn store(&self, key: &CacheKey) -> Result<(), String>;
}

#[cfg(target_os = "linux")]
struct SecretServiceKeyring;

#[cfg(target_os = "linux")]
impl SecretServiceKeyring {
    fn attributes() -> HashMap<&'static str, &'static str> {
        HashMap::from([
            ("application", "nocturne-deezer"),
            ("purpose", "audio-cache-key"),
        ])
    }
}

#[cfg(target_os = "linux")]
impl Keyring for SecretServiceKeyring {
    fn load(&self) -> Result<Option<CacheKey>, String> {
        let service = SecretService::connect(EncryptionType::Dh).map_err(|e| e.to_string())?;
        let collection = service
            .get_default_collection()
            .map_err(|e| e.to_string())?;
        if collection.is_locked().map_err(|e| e.to_string())? {
            collection.unlock().map_err(|e| e.to_string())?;
        }
        let items = collection
            .search_items(Self::attributes())
            .map_err(|e| e.to_string())?;
        let Some(item) = items.first() else {
            return Ok(None);
        };
        let secret = item.get_secret().map_err(|e| e.to_string())?;
        Ok(<[u8; 32]>::try_from(secret.as_slice())
            .ok()
            .map(CacheKey::new))
    }

    fn store(&self, key: &CacheKey) -> Result<(), String> {
        let service = SecretService::connect(EncryptionType::Dh).map_err(|e| e.to_string())?;
        let collection = service
            .get_default_collection()
            .map_err(|e| e.to_string())?;
        collection
            .create_item(
                LABEL,
                Self::attributes(),
                key.bytes(),
                true,
                "application/octet-stream",
            )
            .map(|_| ())
            .map_err(|e| e.to_string())
    }
}

/// Anahtarı DPAPI ile şifreleyip kullanıcının yerel veri dizininde tutar.
#[cfg(target_os = "windows")]
struct DpapiKeyring;

#[cfg(target_os = "windows")]
impl DpapiKeyring {
    fn path() -> Result<PathBuf, String> {
        dirs::data_local_dir()
            .map(|dir| dir.join("Nocturne").join("audio_cache.dpapi"))
            .ok_or_else(|| "yerel veri dizini bulunamadı".to_string())
    }
}

#[cfg(target_os = "windows")]
impl Keyring for DpapiKeyring {
    fn load(&self) -> Result<Option<CacheKey>, String> {
        let sealed = match fs::read_to_string(Self::path()?) {
            Ok(sealed) => sealed,
            Err(error) if error.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(error) => return Err(error.to_string()),
        };
        // Çözülemeyen kayıt (ör. başka hesaptan kopyalanmış profil) bir daha açılmaz.
        Ok(crate::integrations::dpapi_unprotect_string(sealed.trim())
            .and_then(|hex| key_from_hex(&hex)))
    }

    fn store(&self, key: &CacheKey) -> Result<(), String> {
        let hex: String = key.bytes().iter().map(|b| format!("{b:02x}")).collect();
        let sealed = crate::integrations::dpapi_protect_string(&hex)
            .ok_or_else(|| "DPAPI kullanılamıyor".to_string())?;
        let path = Self::path()?;
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        }
        fs::write(path, sealed).map_err(|e| e.to_string())
    }
}

#[cfg(any(target_os = "windows", test))]
fn key_from_hex(hex: &str) -> Option<CacheKey> {
    let mut bytes = [0u8; 32];
    if hex.len() != 64 || !hex.is_ascii() {
        return None;
    }
    for (index, byte) in bytes.iter_mut().enumerate() {
        *byte = u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).ok()?;
    }
    Some(CacheKey::new(bytes))
}

/// `~/.config/Nocturne/audio_cache.key` (Windows'ta `%APPDATA%`).
pub fn key_file_path() -> PathBuf {
    dirs::config_dir()
        .unwrap_or_else(|| PathBuf::from("."))
        .join("Nocturne")
        .join("audio_cache.key")
}

/// `expected`: önbellekteki girdilerin anahtar parmak izi (girdi yoksa `None`).
/// Anahtarlık yanıt vermeyebileceği için arka plan iş parçacığında çağrılır.
pub fn resolve(expected: Option<&str>) -> Result<CacheKey, String> {
    #[cfg(target_os = "linux")]
    let keyring = SecretServiceKeyring;
    #[cfg(target_os = "windows")]
    let keyring = DpapiKeyring;
    resolve_with(&keyring, &key_file_path(), expected)
}

fn resolve_with(
    keyring: &impl Keyring,
    file: &Path,
    expected: Option<&str>,
) -> Result<CacheKey, String> {
    let matches = |key: &CacheKey| expected.is_none_or(|id| key.id() == id);

    let from_file = read_key_file(file).map_err(|e| format!("Anahtar dosyası okunamadı: {e}"))?;
    if let Some(key) = from_file.as_ref().filter(|key| matches(key)) {
        return Ok(key.clone());
    }
    let from_keyring = keyring.load();
    match &from_keyring {
        Ok(Some(key)) if matches(key) => return Ok(key.clone()),
        Err(error) if expected.is_some() => {
            return Err(format!("Sistem anahtarlığına erişilemiyor: {error}"));
        }
        _ => {}
    }

    // Beklenen anahtar kesin olarak yok: mevcut bir anahtar kullanılır ya da
    // yenisi üretilir; eski girdileri önbellek siler.
    if let Ok(Some(key)) = from_keyring {
        return Ok(key);
    }
    if let Some(key) = from_file {
        return Ok(key);
    }
    let key = CacheKey::generate();
    if let Err(error) = keyring.store(&key) {
        eprintln!("[Nocturne] Anahtarlık kullanılamıyor, anahtar dosyaya yazılıyor: {error}");
        write_key_file(file, &key).map_err(|e| format!("Anahtar dosyası yazılamadı: {e}"))?;
    }
    Ok(key)
}

fn read_key_file(path: &Path) -> io::Result<Option<CacheKey>> {
    match fs::read(path) {
        Ok(bytes) => Ok(<[u8; 32]>::try_from(bytes.as_slice())
            .ok()
            .map(CacheKey::new)),
        Err(error) if error.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error),
    }
}

fn write_key_file(path: &Path, key: &CacheKey) -> io::Result<()> {
    if let Some(dir) = path.parent() {
        let mut builder = fs::DirBuilder::new();
        builder.recursive(true);
        #[cfg(unix)]
        std::os::unix::fs::DirBuilderExt::mode(&mut builder, 0o700);
        builder.create(dir)?;
    }
    // Bozuk (yanlış boyutlu) eski dosya varsa izinleri korunmadan yeniden yazılır.
    match fs::remove_file(path) {
        Err(error) if error.kind() != io::ErrorKind::NotFound => return Err(error),
        _ => {}
    }
    let mut options = fs::OpenOptions::new();
    options.write(true).create_new(true);
    #[cfg(unix)]
    std::os::unix::fs::OpenOptionsExt::mode(&mut options, 0o600);
    let mut file = options.open(path)?;
    file.write_all(key.bytes())?;
    file.sync_all()
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::cell::RefCell;
    use std::os::unix::fs::PermissionsExt;

    #[derive(Default)]
    struct FakeKeyring {
        broken: bool,
        stored: RefCell<Option<CacheKey>>,
    }

    impl Keyring for FakeKeyring {
        fn load(&self) -> Result<Option<CacheKey>, String> {
            if self.broken {
                return Err("yok".into());
            }
            Ok(self.stored.borrow().clone())
        }

        fn store(&self, key: &CacheKey) -> Result<(), String> {
            if self.broken {
                return Err("yok".into());
            }
            *self.stored.borrow_mut() = Some(key.clone());
            Ok(())
        }
    }

    fn temp_file(name: &str) -> PathBuf {
        let dir =
            std::env::temp_dir().join(format!("nocturne-cache-key-{}-{name}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        dir.join("audio_cache.key")
    }

    #[test]
    fn keyring_is_preferred_and_no_file_is_written() {
        let file = temp_file("keyring");
        let ring = FakeKeyring::default();
        let key = resolve_with(&ring, &file, None).unwrap();
        assert!(!file.exists());
        assert!(resolve_with(&ring, &file, Some(&key.id())).unwrap() == key);
    }

    #[test]
    fn without_a_keyring_the_key_goes_to_a_private_file() {
        let file = temp_file("file");
        let ring = FakeKeyring {
            broken: true,
            ..Default::default()
        };
        let key = resolve_with(&ring, &file, None).unwrap();
        let mode = fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
        assert!(resolve_with(&ring, &file, Some(&key.id())).unwrap() == key);
        let _ = fs::remove_dir_all(file.parent().unwrap());
    }

    #[test]
    fn an_unreachable_keyring_never_replaces_the_key_of_existing_entries() {
        let file = temp_file("unreachable");
        let ring = FakeKeyring {
            broken: true,
            ..Default::default()
        };
        assert!(resolve_with(&ring, &file, Some("baska")).is_err());
        assert!(!file.exists());
    }

    #[test]
    fn hex_keys_round_trip_and_reject_malformed_input() {
        let key = CacheKey::generate();
        let hex: String = key.bytes().iter().map(|b| format!("{b:02x}")).collect();
        assert!(key_from_hex(&hex) == Some(key));
        for bad in ["", &hex[1..], &"g".repeat(64), &"é".repeat(32)] {
            assert!(key_from_hex(bad).is_none());
        }
    }

    #[test]
    fn a_key_that_is_definitely_gone_is_replaced() {
        let file = temp_file("gone");
        let ring = FakeKeyring::default();
        let key = resolve_with(&ring, &file, Some("silinmis")).unwrap();
        assert_ne!(key.id(), "silinmis");
        assert!(ring.stored.borrow().as_ref() == Some(&key));
    }
}
