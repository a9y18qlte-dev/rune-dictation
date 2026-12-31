#!/usr/bin/env python3
"""Dictado local ligero para el botón de micrófono de OpenCode (Rune) Desktop.

Un solo script lo hace todo: se instala en ~/.local/bin, descarga y verifica por SHA-256
el sidecar Rust y los modelos si faltan, crea el autostart y expone la API local de
captura de Hex (/dictations) en 127.0.0.1, reutilizando tinyasr.

Uso:
  python3 rune-dictation --install    # lo hace TODO: quita Hex, instala Rune Desktop,
                                      # el plugin TUI, descarga/verifica el motor y arranca
  rune-dictation --start              # asegura el motor y arranca en segundo plano
  rune-dictation --status             # consulta si está corriendo
  rune-dictation --stop               # detiene el servicio
  rune-dictation --doctor             # diagnóstico de archivos, endpoint y API
  rune-dictation --uninstall          # desinstala (--uninstall --purge borra modelos)
  rune-dictation                      # corre en primer plano (para depurar)
"""

import gzip
import hashlib
import http.server
import json
import os
import queue as queue_mod
import secrets
import shutil
import signal
import subprocess
import sys
import tarfile
import threading
import time
import urllib.error
import urllib.request
from pathlib import Path

# --- Config (tuyo si quieres cambiarlo) ---
# TODO (opcional, para ti): cambia LANGUAGE a "en" si quieres dictar solo en inglés,
# o "it" / "pt" para italiano/portugués. "es" incluye también inglés.
# También se puede override con variables de entorno.
LANGUAGE = os.environ.get("RUNE_DICTATION_LANGUAGE", "es")
HOME = Path.home()
CACHE = Path(os.environ.get("RUNE_DICTATION_CACHE", str(HOME / ".cache/opencode-voicer")))
ASR = Path(os.environ.get("RUNE_DICTATION_ASR", str(CACHE / "models/tinyasr-4171b3a/en-es-it-pt.tzf")))
VAD = Path(os.environ.get("RUNE_DICTATION_VAD", str(CACHE / "models/tinyasr-4171b3a/silero_vad.onnx")))
SIDECAR = Path(os.environ.get("RUNE_DICTATION_SIDECAR", str(CACHE / "engine/0.2.0/linux-x64/opencode-voicer-sidecar")))
STATE = Path(os.environ.get("RUNE_DICTATION_STATE", str(HOME / ".local/state/rune-dictation")))
ENDPOINT = Path(os.environ.get("RUNE_DICTATION_ENDPOINT", str(HOME / ".local/share/hex/local-api.json")))
BIN = Path(os.environ.get("RUNE_DICTATION_BIN_DIR", str(HOME / ".local/bin"))) / "rune-dictation"
AUTOSTART = Path(os.environ.get("XDG_CONFIG_HOME", str(HOME / ".config"))) / "autostart/rune-dictation.desktop"
PIDFILE = STATE / "rune-dictation.pid"
LOGFILE = STATE / "rune-dictation.log"
TOKEN = secrets.token_urlsafe(32)

# Resto del ecosistema que este script también deja listo
RUNE_VERSION = "0.0.0-dev-611"
RUNE_ASSET = f"OpenCode-Rune-{RUNE_VERSION}-linux-x64.tar.zst"
RUNE_URL = f"https://github.com/anomalyco/opencode-rune/releases/download/v{RUNE_VERSION}/{RUNE_ASSET}"
RUNE_SHA = "259bbbabaed8c327c5d8983091356b5f3ea6b8066312831b64f61b61945fb3b2"
RUNE_SIZE = 182631174
RUNE_DIR = HOME / ".local/opt" / f"OpenCode-Rune-{RUNE_VERSION}"
RUNE_BIN = HOME / ".local/bin/opencode-rune"
CONFIG = Path(os.environ.get("XDG_CONFIG_HOME", str(HOME / ".config")))
CLI_JSON = CONFIG / "opencode/cli.json"
HEX_INSTALLER = "https://anoma.ly/hex/files/install-linux.sh"

# Artefactos verificados (SHA-256 del archivo descargado, tal como los publica el upstream)
TINYASR_COMMIT = "4171b3adb0b5fbeb99864435910d21cc40057652"
SIDECAR_BASE = "https://github.com/alexpozdnyakof/opencode-voicer/releases/download/v0.2.0"
MODEL_MIRROR = "https://github.com/alexpozdnyakof/opencode-voicer/releases/download/models-4171b3a"
MODEL_UPSTREAM = f"https://raw.githubusercontent.com/dkaraush/tinyasr/{TINYASR_COMMIT}/models"


# ---------------------------------------------------------------------------
# Auto-instalación: descargas verificadas, self-install y autostart
# ---------------------------------------------------------------------------

def sha256_file(path):
    h = hashlib.sha256()
    with open(path, "rb") as f:
        for chunk in iter(lambda: f.read(1 << 20), b""):
            h.update(chunk)
    return h.hexdigest()


def fetch(url_list, sha, size, dest):
    """Descarga el primero de los URLs que coincida con tamaño y SHA-256."""
    dest.parent.mkdir(parents=True, exist_ok=True)
    for url in url_list:
        tmp = dest.with_suffix(dest.suffix + ".part")
        try:
            print(f"[rune-dictation] descargando {dest.name} ...", flush=True)
            with urllib.request.urlopen(url, timeout=90) as r, open(tmp, "wb") as f:
                shutil.copyfileobj(r, f)
            got = tmp.stat().st_size
            if size is not None and got != size:
                print(f"  tamaño incorrecto ({got} != {size}), probando otra fuente", flush=True)
                tmp.unlink(missing_ok=True)
                continue
            if sha256_file(tmp) != sha:
                print("  SHA-256 no coincide, probando otra fuente", flush=True)
                tmp.unlink(missing_ok=True)
                continue
            return tmp
        except (urllib.error.URLError, OSError) as e:
            print(f"  falló {url}: {e}", flush=True)
            tmp.unlink(missing_ok=True)
    raise RuntimeError(f"no se pudo verificar {dest.name}")


def ensure_assets():
    """Baja el sidecar Rust y los modelos solo si faltan; nunca instala nada sin verificar."""
    if not SIDECAR.is_file():
        asset = "opencode-voicer-sidecar-linux-x64.tar.gz"
        tmp = fetch([f"{SIDECAR_BASE}/{asset}"],
                    "a63a5661073ce245c8908c0e00e69cc2bf6065630aa64cbbbf75f82349e8fdf3",
                    738529, CACHE / "downloads" / asset)
        SIDECAR.parent.mkdir(parents=True, exist_ok=True)
        with tarfile.open(tmp, "r:gz") as tar:
            member = next((m for m in tar.getmembers() if m.name.startswith("opencode-voicer-sidecar")), None)
            if member is None or not member.isfile():
                raise RuntimeError("el tar del sidecar no trae el binario")
            with tar.extractfile(member) as src, open(SIDECAR, "wb") as dst:
                shutil.copyfileobj(src, dst)
        SIDECAR.chmod(0o755)
        tmp.unlink(missing_ok=True)
        print(f"[rune-dictation] sidecar Rust listo: {SIDECAR}", flush=True)

    if not ASR.is_file():
        name = "en-es-it-pt.tzf.gz"
        tmp = fetch([f"{MODEL_MIRROR}/{name}", f"{MODEL_UPSTREAM}/{name}"],
                    "7f2dcfcf16abd076769291aff538afa48ae08697c1ec69b90c7b9896f28b2e20",
                    32201841, CACHE / "downloads" / name)
        ASR.parent.mkdir(parents=True, exist_ok=True)
        with gzip.open(tmp, "rb") as src, open(ASR, "wb") as dst:
            shutil.copyfileobj(src, dst)
        tmp.unlink(missing_ok=True)
        print(f"[rune-dictation] modelo listo: {ASR}", flush=True)

    if not VAD.is_file():
        name = "silero_vad.onnx.gz"
        tmp = fetch([f"{MODEL_MIRROR}/{name}", f"{MODEL_UPSTREAM}/{name}"],
                    "4f4fd094f7d05a852d037c5c190c91fd2c0b87047f4f788da63ad7322e7fbc13",
                    1936861, CACHE / "downloads" / name)
        VAD.parent.mkdir(parents=True, exist_ok=True)
        with gzip.open(tmp, "rb") as src, open(VAD, "wb") as dst:
            shutil.copyfileobj(src, dst)
        tmp.unlink(missing_ok=True)
        print(f"[rune-dictation] VAD listo: {VAD}", flush=True)


def ensure_self_install():
    src = Path(__file__).resolve()
    BIN.parent.mkdir(parents=True, exist_ok=True)
    if src == BIN.resolve():
        BIN.chmod(0o755)
        return
    shutil.copyfile(src, BIN)
    BIN.chmod(0o755)
    print(f"[rune-dictation] instalado en {BIN}", flush=True)


def ensure_autostart():
    AUTOSTART.parent.mkdir(parents=True, exist_ok=True)
    if not AUTOSTART.is_file():
        AUTOSTART.write_text(
            "[Desktop Entry]\n"
            "Type=Application\n"
            "Name=Rune Dictation\n"
            "Comment=Dictado local ligero para OpenCode (Rune) Desktop\n"
            f"Exec={BIN} --start\n"
            "Terminal=false\n"
            "X-GNOME-Autostart-enabled=true\n"
            "NoDisplay=true\n"
        )
        print(f"[rune-dictation] autostart creado: {AUTOSTART}", flush=True)


def setup():
    ensure_self_install()
    ensure_assets()
    ensure_autostart()


# ---------------------------------------------------------------------------
# Ecosistema completo: quitar Hex pesado, dejar Rune Desktop y el plugin TUI
# ---------------------------------------------------------------------------

def remove_hex():
    """Desinstala Hex completo si está instalado (este puente lo reemplaza)."""
    installed = ((HOME / ".local/bin/hex").is_file()
                 or (HOME / ".local/share/hex/current/hex").is_file()
                 or (HOME / ".local/share/applications/anomaly.hex.desktop").is_file())
    if not installed:
        return
    print("[rune-dictation] quitando Hex completo (no lo necesitamos) ...", flush=True)
    STATE.mkdir(parents=True, exist_ok=True)
    tmp = STATE / "hex-uninstall.sh"
    try:
        req = urllib.request.Request(HEX_INSTALLER)
        with urllib.request.urlopen(req, timeout=60) as r, open(tmp, "wb") as f:
            shutil.copyfileobj(r, f)
        subprocess.run(["sh", str(tmp), "uninstall"], check=True)
    except Exception as e:
        print(f"[rune-dictation] no se pudo correr el uninstaller de Hex: {e}", file=sys.stderr, flush=True)
    finally:
        tmp.unlink(missing_ok=True)


def install_rune_desktop():
    """Instala OpenCode (Rune) Desktop verificado si no está presente."""
    if RUNE_BIN.is_file():
        return
    if not shutil.which("zstd"):
        print("[rune-dictation] aviso: falta zstd, no se pudo instalar Rune Desktop", file=sys.stderr, flush=True)
        return
    print(f"[rune-dictation] instalando OpenCode (Rune) {RUNE_VERSION} ...", flush=True)
    tmp = fetch([RUNE_URL], RUNE_SHA, RUNE_SIZE, CACHE / "downloads" / RUNE_ASSET)
    RUNE_DIR.mkdir(parents=True, exist_ok=True)
    subprocess.run(["tar", "--zstd", "-xf", str(tmp), "-C", str(RUNE_DIR)], check=True)
    RUNE_BIN.parent.mkdir(parents=True, exist_ok=True)
    RUNE_BIN.symlink_to(os.path.relpath(RUNE_DIR / "bin/opencode-rune", RUNE_BIN.parent))
    desktop = HOME / ".local/share/applications/opencode-rune.desktop"
    desktop.parent.mkdir(parents=True, exist_ok=True)
    desktop.write_text(
        "[Desktop Entry]\n"
        "Type=Application\n"
        "Name=OpenCode (Rune)\n"
        f"Exec={RUNE_BIN} %u\n"
        "Icon=opencode-rune\n"
        "StartupWMClass=opencode-rune\n"
        "Categories=Development;\n"
        "Terminal=false\n"
        "MimeType=x-scheme-handler/opencode-rune;\n"
    )
    icons = RUNE_DIR / "share/icons/hicolor"
    if icons.is_dir():
        dest = HOME / ".local/share/icons/hicolor"
        dest.mkdir(parents=True, exist_ok=True)
        shutil.copytree(icons, dest, dirs_exist_ok=True)
    if shutil.which("update-desktop-database"):
        subprocess.run(["update-desktop-database", str(desktop.parent)], check=False)
    tmp.unlink(missing_ok=True)
    print(f"[rune-dictation] Rune Desktop listo: {RUNE_BIN}", flush=True)


def install_tui_plugin():
    """Instala opencode-voicer para la TUI con español, conservando otros plugins."""
    cfg = {}
    if CLI_JSON.is_file():
        try:
            cfg = json.loads(CLI_JSON.read_text())
        except ValueError:
            cfg = {}
    plugins = cfg.get("plugins", [])
    has_plugin = any(p == "opencode-voicer" or (isinstance(p, dict) and p.get("package") == "opencode-voicer")
                     for p in plugins)
    if not has_plugin and shutil.which("opencode"):
        subprocess.run(["opencode", "plugin", "add", "opencode-voicer"], check=False)
        try:
            cfg = json.loads(CLI_JSON.read_text())
            plugins = cfg.get("plugins", [])
        except (OSError, ValueError):
            pass
    cfg["$schema"] = "https://opencode.ai/v2/cli.json"
    plugins = [p for p in plugins if not (p == "opencode-voicer"
                                          or (isinstance(p, dict) and p.get("package") == "opencode-voicer"))]
    plugins.append({"package": "opencode-voicer", "options": {"language": LANGUAGE}})
    cfg["plugins"] = plugins
    CLI_JSON.parent.mkdir(parents=True, exist_ok=True)
    CLI_JSON.write_text(json.dumps(cfg, indent=2, ensure_ascii=False) + "\n")
    print(f"[rune-dictation] plugin TUI opencode-voicer (español) listo: {CLI_JSON}", flush=True)


def full_install():
    remove_hex()
    install_rune_desktop()
    install_tui_plugin()
    do_start()


# ---------------------------------------------------------------------------
# Servicio HTTP (API de captura de Hex) + sidecar Rust
# ---------------------------------------------------------------------------

class Sidecar:
    """Habla por JSON-lines con el binario Rust y reparte sus eventos."""

    def __init__(self):
        self.proc = subprocess.Popen(
            [str(SIDECAR)],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            stderr=subprocess.DEVNULL,
            text=True,
            bufsize=1,
        )
        self.lock = threading.Lock()
        self.next_id = 1
        self.waiters = {}      # id -> threading.Event
        self.replies = {}      # id -> dict
        self.partials = []     # frases ya emitidas desde el último start
        self.listeners = []    # colas SSE
        self.ready = threading.Event()
        self.thread = threading.Thread(target=self._read, daemon=True)
        self.thread.start()
        self.ready.wait(timeout=20)
        self.request({"cmd": "load", "asr_path": str(ASR), "vad_path": str(VAD),
                      "language": LANGUAGE, "idle_s": 300}, wait_event="loaded")

    def _read(self):
        for line in self.proc.stdout:
            try:
                ev = json.loads(line)
            except ValueError:
                continue
            kind = ev.get("event")
            if kind == "ready":
                self.ready.set()
            elif kind == "partial":
                text = ev.get("text", "")
                if text:
                    self.partials.append(text)
                    data = json.dumps({"stable": "".join(self.partials), "tentative": ""})
                    for q in list(self.listeners):
                        q.put(data)
            elif kind in ("loaded", "recording", "transcript", "cancelled", "error", "ok", "status"):
                rid = ev.get("id")
                if rid is not None:
                    with self.lock:
                        self.replies[rid] = ev
                        waiter = self.waiters.get(rid)
                        if waiter:
                            waiter.set()
                elif kind == "error":
                    print(f"[rune-dictation] sidecar: {ev.get('message')}", file=sys.stderr, flush=True)

    def request(self, payload, wait_event=None, timeout=180):
        with self.lock:
            rid = self.next_id
            self.next_id += 1
            ev = threading.Event()
            self.waiters[rid] = ev
        msg = dict(payload, id=rid)
        try:
            self.proc.stdin.write(json.dumps(msg, ensure_ascii=False) + "\n")
            self.proc.stdin.flush()
        except (BrokenPipeError, ValueError):
            with self.lock:
                self.waiters.pop(rid, None)
            raise RuntimeError("el sidecar Rust murió")
        if not ev.wait(timeout):
            with self.lock:
                self.waiters.pop(rid, None)
            raise TimeoutError(f"sin respuesta del sidecar ({wait_event or payload.get('cmd')})")
        with self.lock:
            reply = self.replies.pop(rid, {})
            self.waiters.pop(rid, None)
        if reply.get("event") == "error":
            raise RuntimeError(reply.get("message", "error del sidecar"))
        return reply

    def close(self):
        try:
            self.proc.stdin.write('{"cmd":"quit"}\n')
            self.proc.stdin.flush()
            self.proc.wait(timeout=3)
        except Exception:
            self.proc.kill()


class Service:
    def __init__(self, engine):
        self.engine = engine
        self.lock = threading.Lock()
        self.active = None  # {"id": int, "owner": str, "last": float, "done": Event, "text": str, "error": str}
        self.next_id = 1

    def active_ok(self):
        with self.lock:
            if self.active and time.time() - self.active["last"] > 10:
                try:
                    self.engine.request({"cmd": "cancel"}, wait_event="cancelled", timeout=5)
                except Exception:
                    pass
                self._finish_locked("capture-discarded", "")
            return self.active

    def _finish_locked(self, code, text):
        cur = self.active
        if not cur:
            return
        self.active = None
        cur["error"] = code if code else ""
        cur["text"] = text
        cur["done"].set()

    def start(self):
        self.active_ok()
        with self.lock:
            if self.active and not self.active["done"].is_set():
                return None, "dictation-busy"
            self.engine.partials.clear()
            try:
                self.engine.request({"cmd": "start", "stream": True}, wait_event="recording", timeout=30)
            except Exception as e:
                print(f"[rune-dictation] start: {e}", file=sys.stderr, flush=True)
                return None, "service-capture-unavailable"
            did = self.next_id
            self.next_id += 1
            self.active = {"id": did, "owner": secrets.token_urlsafe(24),
                           "last": time.time(), "done": threading.Event(), "text": "", "error": ""}
            return {"id": did, "ownerToken": self.active["owner"]}, None

    def stop(self, did, owner):
        with self.lock:
            cur = self.active
            if not cur or cur["id"] != did:
                return "dictation-not-found", ""
            if cur["owner"] != owner:
                return "forbidden", ""
        try:
            reply = self.engine.request({"cmd": "stop"}, wait_event="transcript", timeout=130)
            text = "".join(self.engine.partials) + reply.get("text", "")
        except Exception as e:
            print(f"[rune-dictation] stop: {e}", file=sys.stderr, flush=True)
            text = "".join(self.engine.partials)
        with self.lock:
            self._finish_locked(None, text)
        return None, text

    def cancel(self, did, owner):
        with self.lock:
            cur = self.active
            if cur and cur["id"] == did and cur["owner"] == owner:
                try:
                    self.engine.request({"cmd": "cancel"}, wait_event="cancelled", timeout=10)
                except Exception:
                    pass
                self._finish_locked("cancelled", "")
                return None
        return "dictation-not-found"

    def reap(self):
        while True:
            time.sleep(2)
            with self.lock:
                cur = self.active
                if cur and time.time() - cur["last"] > 10:
                    print("[rune-dictation] heartbeat vencido", file=sys.stderr, flush=True)
                    try:
                        self.engine.request({"cmd": "cancel"}, wait_event="cancelled", timeout=5)
                    except Exception:
                        pass
                    self._finish_locked("capture-discarded", "")


class Handler(http.server.BaseHTTPRequestHandler):
    protocol_version = "HTTP/1.1"

    def log_message(self, fmt, *args):
        pass

    def send_json(self, status, obj=None):
        body = json.dumps(obj if obj is not None else {}, ensure_ascii=False).encode()
        self.send_response(status)
        self.send_header("Content-Type", "application/json")
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)

    def authorized(self):
        if self.headers.get("Authorization") != f"Bearer {TOKEN}":
            self.send_json(401)
            return False
        return True

    def read_body(self):
        try:
            n = int(self.headers.get("Content-Length", "0"))
        except ValueError:
            return {}
        if n > 65536:
            return {}
        try:
            return json.loads(self.rfile.read(n) or b"{}")
        except ValueError:
            return {}

    def do_GET(self):
        if not self.authorized():
            return
        svc = self.server.svc
        if self.path == "/capabilities":
            return self.send_json(200, {"serviceCapture": True, "dictationPartials": True,
                                        "apiVersion": "2"})
        parts = self.path.split("?")[0].strip("/").split("/")
        if len(parts) == 3 and parts[0] == "dictations" and parts[2] == "partials":
            try:
                did = int(parts[1])
            except ValueError:
                return self.send_json(400, {"code": "invalid-request"})
            with svc.lock:
                cur = svc.active
                if not cur or cur["id"] != did or cur["owner"] != self.headers.get("x-hex-dictation-token"):
                    return self.send_json(404, {"code": "dictation-not-found"})
                queue = queue_mod.Queue()
                svc.engine.listeners.append(queue)
            self.send_response(200)
            self.send_header("Content-Type", "text/event-stream")
            self.send_header("Cache-Control", "no-cache")
            self.end_headers()
            try:
                while True:
                    try:
                        data = queue.get(timeout=5)
                        self.wfile.write(f"data: {data}\n\n".encode())
                        self.wfile.flush()
                    except queue_mod.Empty:
                        with svc.lock:
                            if not svc.active or svc.active["id"] != did:
                                break
                        self.wfile.write(b": keepalive\n\n")
                        self.wfile.flush()
            except (BrokenPipeError, ConnectionResetError):
                pass
            finally:
                with svc.lock:
                    if queue in svc.engine.listeners:
                        svc.engine.listeners.remove(queue)
            return
        self.send_json(404, {"code": "not_found"})

    def do_POST(self):
        if not self.authorized():
            return
        svc = self.server.svc
        parts = self.path.split("?")[0].strip("/").split("/")
        if self.path == "/dictations":
            self.read_body()
            result, err = svc.start()
            if err:
                return self.send_json(409 if err == "dictation-busy" else 503, {"code": err})
            return self.send_json(200, result)
        if len(parts) == 3 and parts[0] == "dictations":
            try:
                did = int(parts[1])
            except ValueError:
                return self.send_json(400, {"code": "invalid-request"})
            action = parts[2]
            owner = self.headers.get("x-hex-dictation-token")
            with svc.lock:
                cur = svc.active
                if not cur or cur["id"] != did:
                    return self.send_json(404, {"code": "dictation-not-found"})
                if owner != cur["owner"]:
                    return self.send_json(403, {"code": "forbidden"})
            if action == "heartbeat":
                with svc.lock:
                    if svc.active and svc.active["id"] == did:
                        svc.active["last"] = time.time()
                return self.send_json(200, {})
            if action == "finish":
                err, text = svc.stop(did, owner)
                return self.send_json(404, {"code": err}) if err else self.send_json(200, {"transcript": text})
            if action == "cancel":
                err = svc.cancel(did, owner)
                return self.send_json(404, {"code": err}) if err else self.send_json(200, {})
        self.send_json(404, {"code": "not_found"})


class Server(http.server.ThreadingHTTPServer):
    daemon_threads = True
    allow_reuse_address = True


def write_endpoint(port):
    ENDPOINT.parent.mkdir(parents=True, exist_ok=True)
    tmp = ENDPOINT.with_suffix(".json.tmp")
    fd = os.open(str(tmp), os.O_WRONLY | os.O_CREAT | os.O_TRUNC, 0o600)
    with os.fdopen(fd, "w") as f:
        json.dump({"port": port, "token": TOKEN, "apiVersion": "2"}, f)
    os.replace(tmp, ENDPOINT)


def run():
    STATE.mkdir(parents=True, exist_ok=True)
    PIDFILE.write_text(str(os.getpid()))
    engine = Sidecar()
    svc = Service(engine)
    threading.Thread(target=svc.reap, daemon=True).start()
    srv = Server(("127.0.0.1", 0), Handler)
    srv.svc = svc
    write_endpoint(srv.server_address[1])
    print(f"[rune-dictation] listo en 127.0.0.1:{srv.server_address[1]} ({ENDPOINT})", flush=True)

    def bye(*_):
        try:
            ENDPOINT.unlink(missing_ok=True)
            PIDFILE.unlink(missing_ok=True)
        finally:
            engine.close()
            sys.exit(0)

    signal.signal(signal.SIGTERM, bye)
    signal.signal(signal.SIGINT, bye)
    try:
        srv.serve_forever()
    finally:
        bye()


# ---------------------------------------------------------------------------
# Comandos
# ---------------------------------------------------------------------------

def pid_running():
    try:
        pid = int(PIDFILE.read_text())
    except (OSError, ValueError):
        return None
    try:
        os.kill(pid, 0)
        return pid
    except OSError:
        return None


def do_start():
    if pid_running():
        print("rune-dictation ya está corriendo")
        return
    setup()
    STATE.mkdir(parents=True, exist_ok=True)
    with open(LOGFILE, "a") as log:
        subprocess.Popen([sys.executable, str(BIN), "--run"],
                         stdin=subprocess.DEVNULL, stdout=log, stderr=log,
                         start_new_session=True)
    for _ in range(80):
        if ENDPOINT.is_file() and pid_running():
            print("rune-dictation iniciado")
            return
        time.sleep(0.25)
    raise RuntimeError(f"no arrancó; revisa {LOGFILE}")


def do_stop():
    pid = pid_running()
    if not pid:
        print("no está corriendo")
        return
    os.kill(pid, signal.SIGTERM)
    for _ in range(40):
        if not pid_running():
            break
        time.sleep(0.25)
    print("rune-dictation detenido")


def do_doctor():
    pid = pid_running()
    print(f"binario:   {'OK' if BIN.is_file() else 'FALTA'}  {BIN}")
    print(f"sidecar:   {'OK' if SIDECAR.is_file() else 'FALTA'}  {SIDECAR}")
    print(f"modelo:    {'OK' if ASR.is_file() else 'FALTA'}  {ASR}")
    print(f"VAD:       {'OK' if VAD.is_file() else 'FALTA'}  {VAD}")
    print(f"autostart: {'OK' if AUTOSTART.is_file() else 'FALTA'}  {AUTOSTART}")
    print(f"servicio:  {'corriendo (pid %s)' % pid if pid else 'detenido'}")
    if ENDPOINT.is_file():
        ep = json.loads(ENDPOINT.read_text())
        print(f"endpoint: 127.0.0.1:{ep['port']}")
        try:
            req = urllib.request.Request(f"http://127.0.0.1:{ep['port']}/capabilities",
                                         headers={"Authorization": f"Bearer {ep['token']}"})
            with urllib.request.urlopen(req, timeout=5) as r:
                print("API:      " + r.read().decode())
        except Exception as e:
            print(f"API:      ERROR ({e})")
    else:
        print("endpoint:  FALTA")


def do_uninstall(purge=False):
    do_stop()
    BIN.unlink(missing_ok=True)
    AUTOSTART.unlink(missing_ok=True)
    ENDPOINT.unlink(missing_ok=True)
    PIDFILE.unlink(missing_ok=True)
    LOGFILE.unlink(missing_ok=True)
    if purge:
        shutil.rmtree(CACHE, ignore_errors=True)
    print("rune-dictation desinstalado" + (" (modelos y sidecar borrados)" if purge else " (los modelos se conservan)"))


def main():
    arg = sys.argv[1] if len(sys.argv) > 1 else ""
    try:
        if arg == "--install":
            full_install()
        elif arg == "--start":
            do_start()
        elif arg == "--stop":
            do_stop()
        elif arg == "--status":
            pid = pid_running()
            print("corriendo (pid %s)" % pid if pid else "detenido")
        elif arg == "--doctor":
            do_doctor()
        elif arg == "--uninstall":
            do_uninstall("--purge" in sys.argv[2:])
        elif arg in ("", "--run"):
            if arg == "--run":
                ensure_assets()
            run()
        else:
            print(__doc__)
            sys.exit(2)
    except Exception as e:
        print(f"[rune-dictation] {e}", file=sys.stderr)
        sys.exit(1)


if __name__ == "__main__":
    main()
