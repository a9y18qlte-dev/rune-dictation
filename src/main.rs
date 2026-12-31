mod json_util;
mod sidecar;

use json_util::{ensure_plugin_in_cli_json, escape, header_val};
use sidecar::{Config as SidecarCfg, Service};
use std::fs::{self, File, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{mpsc, Arc};
use std::time::Duration;

const VERSION: &str = "0.4.0";
const THREAD_STACK: usize = 128 * 1024; // 128 KB por hilo en vez del default de 2 MB
static SHUTDOWN: AtomicBool = AtomicBool::new(false);

// Señales sin crates: libc ya está enlazado. El handler solo escribe un AtomicBool
// (async-signal-safe), y el bucle principal limpia el endpoint y cierra el sidecar.
extern "C" {
    fn signal(sig: i32, handler: extern "C" fn(i32)) -> usize;
}
extern "C" fn on_signal(_sig: i32) {
    SHUTDOWN.store(true, Ordering::SeqCst);
}
fn install_signal_handlers() {
    unsafe {
        signal(15, on_signal); // SIGTERM
        signal(2, on_signal); // SIGINT
        signal(1, on_signal); // SIGHUP
    }
}

// --- TODO (tuyo, opcional) -------------------------------------------------
// Esta función decide el idioma por defecto. Probá cambiar "es" por "en",
// recompilá con `cargo build --release` y corré `rune-dictation --install`
// para ver cómo cambia el dictado. Pista: RUNE_DICTATION_LANGUAGE la pisa
// sin recompilar, así que si la tenés seteada no verás el cambio.
fn default_language() -> &'static str {
    "es"
}

struct Cfg {
    home: PathBuf,
    cache: PathBuf,
    state: PathBuf,
    pid: PathBuf,
    log: PathBuf,
    endpoint: PathBuf,
    bin_dir: PathBuf,
    bin: PathBuf,
    autostart: PathBuf,
    cli_json: PathBuf,
    asr: PathBuf,
    vad: PathBuf,
    sidecar: PathBuf,
    rune_dir: PathBuf,
    rune_bin: PathBuf,
    language: String,
}

impl Cfg {
    fn from_env() -> Self {
        let home = PathBuf::from(std::env::var("HOME").unwrap_or_else(|_| "/home/luis".into()));
        let config = env_path("XDG_CONFIG_HOME", home.join(".config"));
        let cache = env_path("RUNE_DICTATION_CACHE", home.join(".cache/opencode-voicer"));
        let state = env_path(
            "RUNE_DICTATION_STATE",
            home.join(".local/state/rune-dictation"),
        );
        let bin_dir = env_path("RUNE_DICTATION_BIN_DIR", home.join(".local/bin"));
        let model_dir = cache.join("models/tinyasr-4171b3a");
        let sidecar_dir = cache.join("engine/0.2.0/linux-x64");
        let rune_version = "0.0.0-dev-611";
        Self {
            bin: bin_dir.join("rune-dictation"),
            pid: state.join("rune-dictation.pid"),
            log: state.join("rune-dictation.log"),
            endpoint: env_path(
                "RUNE_DICTATION_ENDPOINT",
                home.join(".local/share/hex/local-api.json"),
            ),
            autostart: config.join("autostart/rune-dictation.desktop"),
            cli_json: config.join("opencode/cli.json"),
            asr: env_path("RUNE_DICTATION_ASR", model_dir.join("en-es-it-pt.tzf")),
            vad: env_path("RUNE_DICTATION_VAD", model_dir.join("silero_vad.onnx")),
            sidecar: env_path(
                "RUNE_DICTATION_SIDECAR",
                sidecar_dir.join("opencode-voicer-sidecar"),
            ),
            rune_dir: home
                .join(".local/opt")
                .join(format!("OpenCode-Rune-{rune_version}")),
            rune_bin: bin_dir.join("opencode-rune"),
            language: std::env::var("RUNE_DICTATION_LANGUAGE")
                .unwrap_or_else(|_| default_language().into()),
            home,
            cache,
            state,
            bin_dir,
        }
    }

    fn sidecar_cfg(&self) -> SidecarCfg {
        SidecarCfg {
            sidecar: self.sidecar.clone(),
            asr: self.asr.clone(),
            vad: self.vad.clone(),
            language: self.language.clone(),
        }
    }
}

const RUNE_VERSION: &str = "0.0.0-dev-611";
const RUNE_ASSET: &str = "OpenCode-Rune-0.0.0-dev-611-linux-x64.tar.zst";
const RUNE_SHA: &str = "259bbbabaed8c327c5d8983091356b5f3ea6b8066312831b64f61b61945fb3b2";
const RUNE_SIZE: u64 = 182631174;
const SIDECAR_SHA: &str = "a63a5661073ce245c8908c0e00e69cc2bf6065630aa64cbbbf75f82349e8fdf3";
const ASR_SHA: &str = "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20";
const VAD_SHA: &str = "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13";
const TINYASR_COMMIT: &str = "4171b3adb0b5fbeb99864435910d21cc40057652";
const HEX_INSTALLER: &str = "https://anoma.ly/hex/files/install-linux.sh";

fn env_path(key: &str, fallback: PathBuf) -> PathBuf {
    std::env::var_os(key)
        .filter(|v| !v.is_empty())
        .map(PathBuf::from)
        .unwrap_or(fallback)
}

// ---------------------------------------------------------------------------
// Utilidades de sistema (sin crates: usamos herramientas ya presentes y auditadas)
// ---------------------------------------------------------------------------

fn output(prog: &str, args: &[&str]) -> Result<String, String> {
    let o = Command::new(prog)
        .args(args)
        .output()
        .map_err(|e| format!("no se pudo ejecutar {prog}: {e}"))?;
    if !o.status.success() {
        return Err(format!(
            "{prog} falló: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&o.stdout).trim().to_string())
}

fn run(prog: &str, args: &[&str]) -> Result<(), String> {
    let st = Command::new(prog)
        .args(args)
        .status()
        .map_err(|e| format!("no se pudo ejecutar {prog}: {e}"))?;
    if !st.success() {
        return Err(format!("{prog} terminó con {st}"));
    }
    Ok(())
}

fn sha256(path: &Path) -> Result<String, String> {
    let out = output("sha256sum", &[path.to_str().unwrap_or("")])?;
    Ok(out.split_whitespace().next().unwrap_or("").to_string())
}

/// Descarga con curl y verifica tamaño + SHA-256 antes de publicar el archivo.
/// ¿Por qué `sha256sum` y no una crate crypto? Menos dependencias, compila en
/// segundos y reutiliza una herramienta del sistema ya verificada.
fn fetch(url: &str, dest: &Path, sha: &str, size: u64) -> Result<(), String> {
    if dest.is_file()
        && dest.metadata().map(|m| m.len()).unwrap_or(0) == size
        && sha256(dest).as_deref() == Ok(sha)
    {
        return Ok(());
    }
    fs::create_dir_all(dest.parent().unwrap_or(Path::new("."))).map_err(|e| e.to_string())?;
    let tmp = dest.with_extension("part");
    println!(
        "[rune-dictation] descargando {} ...",
        dest.file_name().unwrap_or_default().to_string_lossy()
    );
    let url_s = url.to_string();
    let tmp_s = tmp.to_string_lossy().to_string();
    run("curl", &["-fsSL", "--retry", "2", "-o", &tmp_s, &url_s])?;
    if fs::metadata(&tmp).map(|m| m.len()).unwrap_or(0) != size
        || sha256(&tmp).as_deref() != Ok(sha)
    {
        let _ = fs::remove_file(&tmp);
        return Err("checksum o tamaño incorrecto".into());
    }
    fs::rename(&tmp, dest).map_err(|e| e.to_string())
}

fn fetch_any(urls: &[&str], dest: &Path, sha: &str, size: u64) -> Result<(), String> {
    for u in urls {
        if fetch(u, dest, sha, size).is_ok() {
            return Ok(());
        }
        println!("  falló {u}, probando otra fuente...");
    }
    Err(format!("no se pudo verificar {}", dest.display()))
}

fn chmod_exec(path: &Path) -> Result<(), String> {
    let mut p = fs::metadata(path).map_err(|e| e.to_string())?.permissions();
    p.set_mode(0o755);
    fs::set_permissions(path, p).map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------
// Auto-instalación: el mismo binario lo deja todo listo
// ---------------------------------------------------------------------------

fn ensure_assets(cfg: &Cfg) -> Result<(), String> {
    let dl = cfg.cache.join("downloads");
    if !cfg.sidecar.is_file() {
        let asset = "opencode-voicer-sidecar-linux-x64.tar.gz";
        let tar = dl.join(asset);
        fetch(&format!("https://github.com/alexpozdnyakof/opencode-voicer/releases/download/v0.2.0/{asset}"),
              &tar, SIDECAR_SHA, 738529)?;
        fs::create_dir_all(cfg.sidecar.parent().unwrap()).map_err(|e| e.to_string())?;
        let dir = cfg.sidecar.parent().unwrap().to_string_lossy().to_string();
        let tar_s = tar.to_string_lossy().to_string();
        run("tar", &["-xzf", &tar_s, "-C", &dir])?;
        chmod_exec(&cfg.sidecar)?;
        let _ = fs::remove_file(&tar);
        println!("[rune-dictation] sidecar Rust listo");
    }
    if !cfg.asr.is_file() {
        let (name, sha, size) = ("en-es-it-pt.tzf.gz", ASR_SHA, 32201841u64);
        let gz = dl.join(name);
        fetch_any(&[
            &format!("https://github.com/alexpozdnyakof/opencode-voicer/releases/download/models-4171b3a/{name}"),
            &format!("https://raw.githubusercontent.com/dkaraush/tinyasr/{TINYASR_COMMIT}/models/{name}"),
        ], &gz, sha, size)?;
        fs::create_dir_all(cfg.asr.parent().unwrap()).map_err(|e| e.to_string())?;
        gunzip(&gz, &cfg.asr)?;
        println!("[rune-dictation] modelo listo");
    }
    if !cfg.vad.is_file() {
        let (name, sha, size) = ("silero_vad.onnx.gz", VAD_SHA, 1936861u64);
        let gz = dl.join(name);
        fetch_any(&[
            &format!("https://github.com/alexpozdnyakof/opencode-voicer/releases/download/models-4171b3a/{name}"),
            &format!("https://raw.githubusercontent.com/dkaraush/tinyasr/{TINYASR_COMMIT}/models/{name}"),
        ], &gz, sha, size)?;
        fs::create_dir_all(cfg.vad.parent().unwrap()).map_err(|e| e.to_string())?;
        gunzip(&gz, &cfg.vad)?;
        println!("[rune-dictation] VAD listo");
    }
    Ok(())
}

fn gunzip(src: &Path, dest: &Path) -> Result<(), String> {
    let s = src.to_string_lossy().to_string();
    let out = Command::new("gzip")
        .arg("-dc")
        .arg(&s)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err("gzip falló".into());
    }
    fs::write(dest, out.stdout).map_err(|e| e.to_string())?;
    let _ = fs::remove_file(src);
    Ok(())
}

fn ensure_self_install(cfg: &Cfg) -> Result<(), String> {
    let me = std::env::current_exe()
        .map_err(|e| e.to_string())?
        .canonicalize()
        .map_err(|e| e.to_string())?;
    fs::create_dir_all(&cfg.bin_dir).map_err(|e| e.to_string())?;
    if me != cfg.bin {
        fs::copy(&me, &cfg.bin).map_err(|e| e.to_string())?;
        chmod_exec(&cfg.bin)?;
        println!("[rune-dictation] instalado en {}", cfg.bin.display());
    }
    Ok(())
}

fn ensure_autostart(cfg: &Cfg) -> Result<(), String> {
    fs::create_dir_all(cfg.autostart.parent().unwrap()).map_err(|e| e.to_string())?;
    if !cfg.autostart.is_file() {
        fs::write(
            &cfg.autostart,
            format!(
                "[Desktop Entry]\nType=Application\nName=Rune Dictation\n\
             Comment=Dictado local ligero para OpenCode (Rune) Desktop\n\
             Exec={} --start\nTerminal=false\nX-GNOME-Autostart-enabled=true\nNoDisplay=true\n",
                cfg.bin.display()
            ),
        )
        .map_err(|e| e.to_string())?;
        println!("[rune-dictation] autostart creado");
    }
    Ok(())
}

fn setup(cfg: &Cfg) -> Result<(), String> {
    ensure_self_install(cfg)?;
    ensure_assets(cfg)?;
    ensure_autostart(cfg)?;
    Ok(())
}

fn remove_hex(cfg: &Cfg) -> Result<(), String> {
    let installed = cfg.home.join(".local/bin/hex").is_file()
        || cfg.home.join(".local/share/hex/current/hex").is_file()
        || cfg
            .home
            .join(".local/share/applications/anomaly.hex.desktop")
            .is_file();
    if !installed {
        return Ok(());
    }
    println!("[rune-dictation] quitando Hex completo (no lo necesitamos) ...");
    fs::create_dir_all(&cfg.state).map_err(|e| e.to_string())?;
    let tmp = cfg.state.join("hex-uninstall.sh");
    let tmp_s = tmp.to_string_lossy().to_string();
    if let Err(e) = run("curl", &["-fsSL", HEX_INSTALLER, "-o", &tmp_s])
        .and_then(|_| run("sh", &[&tmp_s, "uninstall"]))
    {
        eprintln!("[rune-dictation] no se pudo desinstalar Hex: {e}");
    }
    let _ = fs::remove_file(&tmp);
    Ok(())
}

fn install_rune_desktop(cfg: &Cfg) -> Result<(), String> {
    if cfg.rune_bin.is_file() {
        return Ok(());
    }
    if std::process::Command::new("zstd")
        .arg("--version")
        .output()
        .is_err()
    {
        println!("[rune-dictation] aviso: falta zstd, se salta Rune Desktop");
        return Ok(());
    }
    println!("[rune-dictation] instalando OpenCode (Rune) {RUNE_VERSION} ...");
    let tar = cfg.cache.join("downloads").join(RUNE_ASSET);
    fetch(&format!("https://github.com/anomalyco/opencode-rune/releases/download/v{RUNE_VERSION}/{RUNE_ASSET}"),
          &tar, RUNE_SHA, RUNE_SIZE)?;
    fs::create_dir_all(&cfg.rune_dir).map_err(|e| e.to_string())?;
    let tar_s = tar.to_string_lossy().to_string();
    let dir_s = cfg.rune_dir.to_string_lossy().to_string();
    run("tar", &["--zstd", "-xf", &tar_s, "-C", &dir_s])?;
    let target = cfg.rune_dir.join("bin/opencode-rune");
    let rel = pathdiff_simple(cfg.rune_bin.parent().unwrap(), &target);
    let _ = fs::remove_file(&cfg.rune_bin);
    std::os::unix::fs::symlink(&rel, &cfg.rune_bin).map_err(|e| e.to_string())?;
    let desktop = cfg
        .home
        .join(".local/share/applications/opencode-rune.desktop");
    fs::create_dir_all(desktop.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(
        &desktop,
        format!(
            "[Desktop Entry]\nType=Application\nName=OpenCode (Rune)\nExec={} %u\n\
         Icon=opencode-rune\nStartupWMClass=opencode-rune\nCategories=Development;\n\
         Terminal=false\nMimeType=x-scheme-handler/opencode-rune;\n",
            cfg.rune_bin.display()
        ),
    )
    .map_err(|e| e.to_string())?;
    let icons_src = cfg.rune_dir.join("share/icons/hicolor");
    let icons_dst = cfg.home.join(".local/share/icons/hicolor");
    if icons_src.is_dir() {
        let s = icons_src.to_string_lossy().to_string() + "/.";
        let d = icons_dst.to_string_lossy().to_string();
        let _ = run("cp", &["-r", &s, &d]);
    }
    let _ = Command::new("update-desktop-database")
        .arg(desktop.parent().unwrap())
        .status();
    let _ = fs::remove_file(&tar);
    println!("[rune-dictation] Rune Desktop listo");
    Ok(())
}

fn pathdiff_simple(from: &Path, to: &Path) -> PathBuf {
    let a: Vec<_> = from.components().collect();
    let b: Vec<_> = to.components().collect();
    let mut common = 0;
    while common < a.len() && common < b.len() && a[common] == b[common] {
        common += 1;
    }
    let mut out = PathBuf::new();
    for _ in common..a.len() {
        out.push("..");
    }
    for c in &b[common..] {
        out.push(c.as_os_str());
    }
    out
}

fn install_tui_plugin(cfg: &Cfg) -> Result<(), String> {
    let mut text = fs::read_to_string(&cfg.cli_json).unwrap_or_default();
    if !text.contains("opencode-voicer") {
        let _ = run("opencode", &["plugin", "add", "opencode-voicer"]);
        text = fs::read_to_string(&cfg.cli_json).unwrap_or_default();
    }
    let entry = format!(
        "{{\"package\": \"opencode-voicer\", \"options\": {{\"language\": {}}}}}",
        escape(&cfg.language)
    );
    let updated = ensure_plugin_in_cli_json(&text, &entry);
    fs::create_dir_all(cfg.cli_json.parent().unwrap()).map_err(|e| e.to_string())?;
    fs::write(&cfg.cli_json, updated).map_err(|e| e.to_string())?;
    println!(
        "[rune-dictation] plugin TUI opencode-voicer ({}) listo",
        cfg.language
    );
    Ok(())
}

fn full_install(cfg: &Cfg) -> Result<(), String> {
    remove_hex(cfg)?;
    install_rune_desktop(cfg)?;
    install_tui_plugin(cfg)?;
    do_start(cfg)
}

// ---------------------------------------------------------------------------
// Comandos de control
// ---------------------------------------------------------------------------

fn pid_running(cfg: &Cfg) -> Option<u32> {
    let pid: u32 = fs::read_to_string(&cfg.pid).ok()?.trim().parse().ok()?;
    let chk = Command::new("kill")
        .args(["-0", &pid.to_string()])
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .status()
        .ok()?;
    if chk.success() {
        Some(pid)
    } else {
        None
    }
}

fn do_start(cfg: &Cfg) -> Result<(), String> {
    if pid_running(cfg).is_some() {
        println!("rune-dictation ya está corriendo");
        return Ok(());
    }
    setup(cfg)?;
    // Si quedó un endpoint de una corrida anterior muerta, lo limpiamos.
    let _ = fs::remove_file(&cfg.endpoint);
    fs::create_dir_all(&cfg.state).map_err(|e| e.to_string())?;
    // Si ya nos copiamos a ~/.local/bin, arrancamos desde ahí (y no desde un /tmp efímero).
    let me_s = if cfg.bin.is_file() {
        cfg.bin.to_string_lossy().to_string()
    } else {
        std::env::current_exe()
            .map_err(|e| e.to_string())?
            .to_string_lossy()
            .to_string()
    };
    let log = OpenOptions::new()
        .create(true)
        .append(true)
        .open(&cfg.log)
        .map_err(|e| e.to_string())?;
    if Command::new("setsid")
        .arg(&me_s)
        .arg("--run")
        .stdin(Stdio::null())
        .stdout(log.try_clone().map_err(|e| e.to_string())?)
        .stderr(log)
        .spawn()
        .is_err()
    {
        Command::new(&me_s)
            .arg("--run")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
    }
    for _ in 0..80 {
        if cfg.endpoint.is_file() && pid_running(cfg).is_some() {
            println!("rune-dictation iniciado");
            return Ok(());
        }
        std::thread::sleep(Duration::from_millis(250));
    }
    Err(format!("no arrancó; revisa {}", cfg.log.display()))
}

fn do_stop(cfg: &Cfg) -> Result<(), String> {
    let sidecar_pid = cfg.state.join("rune-dictation.sidecar.pid");
    if let Ok(p) = fs::read_to_string(&sidecar_pid) {
        if let Ok(p) = p.trim().parse::<u32>() {
            let _ = run("kill", &[&p.to_string()]);
        }
        let _ = fs::remove_file(&sidecar_pid);
    }
    if let Some(pid) = pid_running(cfg) {
        run("kill", &[&pid.to_string()])?;
        for _ in 0..40 {
            if pid_running(cfg).is_none() {
                break;
            }
            std::thread::sleep(Duration::from_millis(250));
        }
        println!("rune-dictation detenido");
    } else {
        println!("no está corriendo");
    }
    let _ = fs::remove_file(&cfg.endpoint);
    Ok(())
}

fn do_doctor(cfg: &Cfg) {
    println!(
        "binario:   {}  {}",
        if cfg.bin.is_file() { "OK" } else { "FALTA" },
        cfg.bin.display()
    );
    println!(
        "sidecar:   {}  {}",
        if cfg.sidecar.is_file() { "OK" } else { "FALTA" },
        cfg.sidecar.display()
    );
    println!(
        "modelo:    {}  {}",
        if cfg.asr.is_file() { "OK" } else { "FALTA" },
        cfg.asr.display()
    );
    println!(
        "VAD:       {}  {}",
        if cfg.vad.is_file() { "OK" } else { "FALTA" },
        cfg.vad.display()
    );
    println!(
        "autostart: {}  {}",
        if cfg.autostart.is_file() {
            "OK"
        } else {
            "FALTA"
        },
        cfg.autostart.display()
    );
    match pid_running(cfg) {
        Some(p) => println!("servicio:  corriendo (pid {p})"),
        None => println!("servicio:  detenido"),
    }
    if let Ok(ep) = fs::read_to_string(&cfg.endpoint) {
        if let (Some(port), Some(token)) = (
            json_util::field_u64(&ep, "port"),
            json_util::field_str(&ep, "token"),
        ) {
            println!("endpoint: 127.0.0.1:{port}");
            if let Ok(mut s) = TcpStream::connect(("127.0.0.1", port as u16)) {
                let req = format!("GET /capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer {token}\r\nConnection: close\r\n\r\n");
                let _ = s.write_all(req.as_bytes());
                let mut resp = String::new();
                let _ = s.read_to_string(&mut resp);
                if let Some(body) = resp.split("\r\n\r\n").nth(1) {
                    println!("API:      {body}");
                }
            } else {
                println!("API:      ERROR (no responde)");
            }
        }
    } else {
        println!("endpoint:  FALTA");
    }
}

fn do_uninstall(cfg: &Cfg, purge: bool) -> Result<(), String> {
    let _ = do_stop(cfg);
    let _ = fs::remove_file(&cfg.bin);
    let _ = fs::remove_file(&cfg.autostart);
    let _ = fs::remove_file(&cfg.pid);
    let _ = fs::remove_file(&cfg.log);
    let _ = fs::remove_file(cfg.state.join("rune-dictation.sidecar.pid"));
    if purge {
        let _ = fs::remove_dir_all(&cfg.cache);
    }
    println!(
        "rune-dictation desinstalado{}",
        if purge {
            " (modelos y sidecar borrados)"
        } else {
            " (los modelos se conservan)"
        }
    );
    Ok(())
}

// ---------------------------------------------------------------------------
// Servidor HTTP local (API de captura de Hex)
// ---------------------------------------------------------------------------

fn random_token() -> String {
    let mut buf = [0u8; 24];
    if File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .is_err()
    {
        let n = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos() as u64)
            .unwrap_or(0);
        buf[..8].copy_from_slice(&n.to_le_bytes());
    }
    buf.iter().map(|b| format!("{b:02x}")).collect()
}

fn serve(cfg: &Cfg) -> Result<(), String> {
    install_signal_handlers();
    ensure_assets(cfg)?;
    fs::create_dir_all(&cfg.state).map_err(|e| e.to_string())?;
    fs::write(&cfg.pid, std::process::id().to_string()).map_err(|e| e.to_string())?;
    let token = random_token();

    let sc = sidecar::Sidecar::spawn(&cfg.sidecar_cfg())?;
    fs::write(
        cfg.state.join("rune-dictation.sidecar.pid"),
        sc.pid().to_string(),
    )
    .map_err(|e| e.to_string())?;
    let svc = Arc::new(Service::new(sc));
    let reaper = svc.clone();
    std::thread::spawn(move || reaper.reap_loop());

    let listener = TcpListener::bind(("127.0.0.1", 0)).map_err(|e| e.to_string())?;
    let port = listener.local_addr().map_err(|e| e.to_string())?.port();
    fs::create_dir_all(cfg.endpoint.parent().unwrap()).map_err(|e| e.to_string())?;
    let tmp = cfg.endpoint.with_extension("json.tmp");
    let mut f = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    write!(
        f,
        "{{\"port\":{port},\"token\":{},\"apiVersion\":\"2\"}}",
        escape(&token)
    )
    .map_err(|e| e.to_string())?;
    drop(f);
    fs::rename(&tmp, &cfg.endpoint).map_err(|e| e.to_string())?;
    println!(
        "[rune-dictation] listo en 127.0.0.1:{port} ({})",
        cfg.endpoint.display()
    );

    // Non-blocking + flag de señal: al recibir SIGTERM/SIGINT limpiamos el
    // endpoint, el PID y cerramos el sidecar en vez de dejar archivos huesped.
    listener.set_nonblocking(true).map_err(|e| e.to_string())?;
    loop {
        match listener.accept() {
            Ok((stream, _)) => {
                let svc = svc.clone();
                let token = token.clone();
                let _ = std::thread::Builder::new()
                    .name("http".into())
                    .stack_size(THREAD_STACK)
                    .spawn(move || handle(stream, svc, token));
            }
            Err(e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                if SHUTDOWN.load(Ordering::SeqCst) {
                    break;
                }
                std::thread::sleep(Duration::from_millis(100));
            }
            Err(e) => return Err(format!("accept: {e}")),
        }
    }
    let _ = fs::remove_file(&cfg.endpoint);
    let _ = fs::remove_file(&cfg.pid);
    let _ = fs::remove_file(cfg.state.join("rune-dictation.sidecar.pid"));
    drop(svc); // Drop del Sidecar envía {"cmd":"quit"}
    Ok(())
}

fn send_json(mut s: TcpStream, status: &str, body: &str) {
    let resp = format!(
        "HTTP/1.1 {status}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        body.len()
    );
    let _ = s.write_all(resp.as_bytes());
}

fn handle(mut stream: TcpStream, svc: Arc<Service>, token: String) {
    let mut reader = BufReader::new(match stream.try_clone() {
        Ok(c) => c,
        Err(_) => return,
    });
    let mut head = String::new();
    loop {
        let mut line = String::new();
        if reader.read_line(&mut line).unwrap_or(0) == 0 {
            return;
        }
        head.push_str(&line);
        if head.ends_with("\r\n\r\n") || head.len() > 16384 {
            break;
        }
    }
    let mut lines = head.lines();
    let req = lines.next().unwrap_or("");
    let mut parts = req.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("").split('?').next().unwrap_or("");
    if let Some(n) = header_val(&head, "content-length").and_then(|v| v.parse::<usize>().ok()) {
        if n <= 65536 {
            let mut drain = vec![0u8; n];
            let _ = reader.read_exact(&mut drain);
        }
    }
    if header_val(&head, "authorization").as_deref() != Some(format!("Bearer {token}").as_str()) {
        send_json(stream, "401 Unauthorized", "");
        return;
    }

    if method == "GET" && path == "/capabilities" {
        return send_json(
            stream,
            "200 OK",
            r#"{"serviceCapture":true,"dictationPartials":true,"apiVersion":"2"}"#,
        );
    }
    if method == "POST" && path == "/dictations" {
        return match svc.start() {
            Ok(c) => send_json(
                stream,
                "200 OK",
                &format!("{{\"id\":{},\"ownerToken\":{}}}", c.id, escape(&c.owner)),
            ),
            Err("dictation-busy") => {
                send_json(stream, "409 Conflict", r#"{"code":"dictation-busy"}"#)
            }
            Err(code) => send_json(
                stream,
                "503 Service Unavailable",
                &format!("{{\"code\":\"{code}\"}}"),
            ),
        };
    }

    let seg: Vec<&str> = path.trim_matches('/').split('/').collect();
    if seg.len() == 3 && seg[0] == "dictations" && seg[2] == "partials" && method == "GET" {
        let Ok(id) = seg[1].parse::<u64>() else {
            return send_json(stream, "400 Bad Request", r#"{"code":"invalid-request"}"#);
        };
        if !svc.active_id().is_some_and(|(aid, owner)| {
            aid == id && Some(owner) == header_val(&head, "x-hex-dictation-token")
        }) {
            return send_json(stream, "404 Not Found", r#"{"code":"dictation-not-found"}"#);
        }
        let (tx, rx) = mpsc::channel::<String>();
        svc.sidecar().add_listener(tx);
        let hdr = "HTTP/1.1 200 OK\r\nContent-Type: text/event-stream\r\nCache-Control: no-cache\r\nConnection: close\r\n\r\n";
        if stream.write_all(hdr.as_bytes()).is_err() {
            return;
        }
        loop {
            match rx.recv_timeout(Duration::from_secs(5)) {
                Ok(data) => {
                    if !data.is_empty() && stream.write_all(data.as_bytes()).is_err() {
                        break;
                    }
                }
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !svc.active_id().is_some_and(|(aid, _)| aid == id) {
                        break;
                    }
                    if stream.write_all(b": keepalive\n\n").is_err() {
                        break;
                    }
                }
                Err(_) => break,
            }
        }
        return;
    }
    if seg.len() == 3 && seg[0] == "dictations" && method == "POST" {
        let Ok(id) = seg[1].parse::<u64>() else {
            return send_json(stream, "400 Bad Request", r#"{"code":"invalid-request"}"#);
        };
        let owner = header_val(&head, "x-hex-dictation-token").unwrap_or_default();
        if !svc
            .active_id()
            .is_some_and(|(aid, o)| aid == id && o == owner)
        {
            return send_json(stream, "404 Not Found", r#"{"code":"dictation-not-found"}"#);
        }
        match seg[2] {
            "heartbeat" => match svc.heartbeat(id, &owner) {
                Ok(()) => send_json(stream, "200 OK", "{}"),
                Err(c) => send_json(stream, "404 Not Found", &format!("{{\"code\":\"{c}\"}}")),
            },
            "finish" => match svc.finish(id, &owner) {
                Ok(text) => send_json(
                    stream,
                    "200 OK",
                    &format!("{{\"transcript\":{}}}", escape(&text)),
                ),
                Err(c) => send_json(stream, "404 Not Found", &format!("{{\"code\":\"{c}\"}}")),
            },
            "cancel" => match svc.cancel(id, &owner) {
                Ok(()) => send_json(stream, "200 OK", "{}"),
                Err(c) => send_json(stream, "404 Not Found", &format!("{{\"code\":\"{c}\"}}")),
            },
            _ => send_json(stream, "404 Not Found", r#"{"code":"not_found"}"#),
        }
        return;
    }
    send_json(stream, "404 Not Found", r#"{"code":"not_found"}"#)
}

fn main() {
    let cfg = Cfg::from_env();
    let arg = std::env::args().nth(1).unwrap_or_default();
    let res = match arg.as_str() {
        "--install" => full_install(&cfg),
        "--start" => do_start(&cfg),
        "--stop" => do_stop(&cfg),
        "--status" => {
            match pid_running(&cfg) {
                Some(p) => println!("corriendo (pid {p})"),
                None => println!("detenido"),
            }
            Ok(())
        }
        "--doctor" => {
            do_doctor(&cfg);
            Ok(())
        }
        "--version" => {
            println!("rune-dictation {VERSION} (Rust)");
            Ok(())
        }
        "--uninstall" => do_uninstall(&cfg, std::env::args().any(|a| a == "--purge")),
        "" | "--run" => serve(&cfg),
        _ => {
            println!("Uso: rune-dictation [--install|--start|--stop|--status|--doctor|--version|--uninstall [--purge]]");
            Ok(())
        }
    };
    if let Err(e) = res {
        eprintln!("[rune-dictation] {e}");
        std::process::exit(1);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pathdiff_relative_sibling() {
        let from = Path::new("/home/luis/.local/bin");
        let to = Path::new("/home/luis/.local/opt/OpenCode-Rune-0.0.0-dev-611/bin/opencode-rune");
        assert_eq!(
            pathdiff_simple(from, to),
            PathBuf::from("../opt/OpenCode-Rune-0.0.0-dev-611/bin/opencode-rune")
        );
    }

    #[test]
    fn default_language_is_supported_by_pack() {
        // El pack en-es-it-pt incluye español e inglés.
        assert!(matches!(default_language(), "es" | "en" | "it" | "pt"));
    }
}
