//! Mise a jour automatique depuis les releases GitHub, en HTTPS (WinHTTP de Windows).
//! L'exe est remplace sur place ; la nouvelle version sert au prochain lancement.
use std::path::{Path, PathBuf};
use windows::core::{w, Error, Result, HSTRING, PCWSTR};
use windows::Win32::Foundation::{CloseHandle, GetLastError, ERROR_ALREADY_EXISTS, E_FAIL};
use windows::Win32::Networking::WinHttp::*;
use windows::Win32::Security::Cryptography::{BCryptHash, BCRYPT_SHA256_ALG_HANDLE};
use windows::Win32::System::Threading::CreateMutexW;

pub const REPO: &str = "PotDeCarameI/plume";
const MAX_EXE: usize = 64 << 20;

/// Version de ce programme. PLUME_VERSION la remplace pour tester la mise a jour.
pub fn version() -> String {
    std::env::var("PLUME_VERSION").unwrap_or_else(|_| env!("CARGO_PKG_VERSION").into())
}

fn parse(v: &str) -> Option<(u32, u32, u32)> {
    let mut p = v.trim_start_matches('v').split('.').map(|x| x.parse().ok());
    let r = (p.next()??, p.next()??, p.next()??);
    p.next().is_none().then_some(r)
}

/// Version et empreinte SHA-256 de Plume.exe dans la reponse de l'API GitHub.
fn release(json: &str) -> Option<((u32, u32, u32), String)> {
    let after = |s: &str, key: &str| -> Option<String> {
        let rest = &s[s.find(key)? + key.len()..];
        Some(rest[..rest.find('"')?].to_string())
    };
    let v = parse(&after(json, "\"tag_name\":\"")?)?;
    let asset = &json[json.find("\"name\":\"Plume.exe\"")?..];
    let sum = after(asset, "\"digest\":\"sha256:")?.to_lowercase();
    (sum.len() == 64).then_some((v, sum))
}

struct Handle(*mut core::ffi::c_void);
impl Handle {
    fn new(h: *mut core::ffi::c_void) -> Result<Self> {
        if h.is_null() { Err(Error::from_thread()) } else { Ok(Self(h)) }
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

fn get(host: &str, path: &str, max: usize) -> Result<Vec<u8>> {
    unsafe {
        let agent = HSTRING::from(format!("Plume/{}", env!("CARGO_PKG_VERSION")));
        let s = Handle::new(WinHttpOpen(&agent, WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY, PCWSTR::null(), PCWSTR::null(), 0))?;
        WinHttpSetTimeouts(s.0, 10_000, 10_000, 15_000, 15_000)?;
        let c = Handle::new(WinHttpConnect(s.0, &HSTRING::from(host), 443, 0))?;
        let r = Handle::new(WinHttpOpenRequest(
            c.0, w!("GET"), &HSTRING::from(path), PCWSTR::null(), PCWSTR::null(), std::ptr::null(), WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(r.0, None, None, 0, 0, 0)?;
        WinHttpReceiveResponse(r.0, std::ptr::null_mut())?;
        let (mut code, mut len) = (0u32, 4u32);
        WinHttpQueryHeaders(
            r.0, WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER, PCWSTR::null(),
            Some(&mut code as *mut _ as _), &mut len, std::ptr::null_mut(),
        )?;
        if code != 200 {
            return Err(Error::new(E_FAIL, format!("HTTP {code}")));
        }
        let mut out = Vec::new();
        let mut b = vec![0u8; 64 * 1024];
        loop {
            let mut n = 0;
            WinHttpReadData(r.0, b.as_mut_ptr() as _, b.len() as u32, &mut n)?;
            if n == 0 {
                return Ok(out);
            }
            out.extend_from_slice(&b[..n as usize]);
            if out.len() > max {
                return Err(Error::new(E_FAIL, "reponse trop grosse"));
            }
        }
    }
}

fn sha256(d: &[u8]) -> String {
    let mut h = [0u8; 32];
    let _ = unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, d, &mut h) };
    h.iter().map(|x| format!("{x:02x}")).collect()
}

/// Windows permet de renommer un exe en cours d'execution, pas de l'ecraser.
fn swap(exe: &Path, data: &[u8]) -> std::io::Result<()> {
    let (new, old) = (exe.with_extension("new"), exe.with_extension("old"));
    if old.exists() {
        std::fs::remove_file(&old)?;
    }
    std::fs::write(&new, data)?;
    std::fs::rename(exe, &old)?;
    std::fs::rename(&new, exe).inspect_err(|_| {
        let _ = std::fs::rename(&old, exe); // on remet l'ancien
    })
}

/// Cherche et installe une version plus recente. Rend son numero si elle est en place.
pub fn check(exe: &Path) -> Option<String> {
    let fake = std::env::var_os("PLUME_VERSION").is_some();
    if std::env::var_os("PLUME_NO_UPDATE").is_some() || (cfg!(debug_assertions) && !fake) {
        return None;
    }
    unsafe {
        // Une seule instance de Plume a la fois s'en occupe.
        let m = CreateMutexW(None, false, w!("Local\\PlumeMiseAJour")).ok()?;
        if GetLastError() == ERROR_ALREADY_EXISTS {
            let _ = CloseHandle(m);
            return None;
        }
        let r = install(exe);
        // Installee : on garde le verrou jusqu'a la fermeture, pour ne pas recommencer.
        if r.is_none() {
            let _ = CloseHandle(m);
        }
        r
    }
}

fn install(exe: &Path) -> Option<String> {
    // Reste de la mise a jour precedente, une fois l'ancien processus termine.
    let old: PathBuf = exe.with_extension("old");
    for _ in 0..10 {
        if !old.exists() || std::fs::remove_file(&old).is_ok() {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(500));
    }
    let json = get("api.github.com", &format!("/repos/{REPO}/releases/latest"), 1 << 20);
    let json = json.inspect_err(|e| log!("mise a jour : {e}")).ok()?;
    let (v, sum) = release(&String::from_utf8_lossy(&json))?;
    if v <= parse(&version())? {
        return None;
    }
    let v = format!("{}.{}.{}", v.0, v.1, v.2);
    let data = get("github.com", &format!("/{REPO}/releases/download/v{v}/Plume.exe"), MAX_EXE).ok()?;
    if sha256(&data) != sum || !data.starts_with(b"MZ") {
        log!("mise a jour : fichier abime, ignore");
        return None;
    }
    swap(exe, &data).inspect_err(|e| log!("mise a jour : {e}")).ok()?;
    Some(v)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn compare_les_versions_en_nombres() {
        assert!(parse("v0.10.0") > parse("0.9.9"));
        assert_eq!(parse("v1.2"), None);
        assert_eq!(parse("1.2.3-beta"), None);
    }

    #[test]
    fn lit_la_reponse_de_github() {
        let sum = "ab".repeat(32);
        let j = format!(r#"{{"tag_name":"v0.3.1","name":"Plume v0.3.1","assets":[{{"name":"Plume.exe","digest":"sha256:{sum}"}}]}}"#);
        assert_eq!(release(&j), Some(((0, 3, 1), sum)));
        assert_eq!(release(r#"{"message":"rate limit"}"#), None);
        assert_eq!(release(r#"{"tag_name":"v0.3.1","assets":[{"name":"Plume.exe","digest":null}]}"#), None);
    }

    #[test]
    fn empreinte_sha256() {
        assert!(sha256(b"abc").starts_with("ba7816bf8f01cfea"));
    }

    #[test]
    fn remplace_l_exe_et_garde_l_ancien() {
        let d = std::env::temp_dir().join(format!("plume-test-{}", std::process::id()));
        std::fs::create_dir_all(&d).unwrap();
        let exe = d.join("Plume.exe");
        std::fs::write(&exe, "ancien").unwrap();
        swap(&exe, b"nouveau").unwrap();
        assert_eq!(std::fs::read(&exe).unwrap(), b"nouveau");
        assert_eq!(std::fs::read(d.join("Plume.old")).unwrap(), b"ancien");
        assert!(!d.join("Plume.new").exists());
        std::fs::remove_dir_all(&d).unwrap();
    }
}
