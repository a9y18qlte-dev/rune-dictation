# rune-dictation

**Dictado de voz local y muy ligero para el botón de micrófono de OpenCode (Rune) Desktop, escrito en Rust sin dependencias externas.**

**495 KB de binario · ~3 MB de RAM en reposo · ~39 MB en disco total · sin ventana · sin nube · sin API keys · sin `sudo`.**

```
OpenCode (Rune) Desktop  ──(botón mic / atajo)──►  rune-dictation (Rust)  ──(JSON-lines)──►  sidecar Rust (tinyasr)
        │                                            │                                          │
        └── lee ~/.local/share/hex/local-api.json ◄──┘                             micrófono + modelo local
```

---

## Qué es propio y qué es de terceros

**Lo único creado acá es el puente** (`src/main.rs`, `src/sidecar.rs`, `src/json_util.rs` en Rust; `rune-dictation.py` queda solo como referencia de la versión anterior y **no se instala**). El binario también **orquesta** la instalación y configuración del resto, pero **no escribí ni mantengo esas herramientas**:

| Herramienta | Autor | Qué hace este binario con ella |
| --- | --- | --- |
| OpenCode (Rune) Desktop | [`anomalyco/opencode-rune`](https://github.com/anomalyco/opencode-rune) | Descarga y verifica el release oficial si no está instalado |
| Plugin TUI + sidecar Rust | [`alexpozdnyakof/opencode-voicer`](https://github.com/alexpozdnyakof/opencode-voicer) | Instala el plugin y ejecuta el binario precompilado del sidecar |
| tinyasr + Silero VAD | [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr), [`snakers4/silero-vad`](https://github.com/snakers4/silero-vad) | Descarga y verifica los modelos |
| Contrato `/dictations` | [`anomalyco/hex`](https://github.com/anomalyco/hex) + `crates/hex-client` | Es la interfaz que implementa el puente |
| Hex (app completa) | `anomalyco` | La **desinstala** si estaba, porque el puente la reemplaza |

La licencia MIT de este repo cubre **solo el código del puente**; cada dependencia ajena conserva su licencia original (el sidecar y los modelos tinyasr son GPL-3.0-or-later y corren como proceso separado).

---

## La idea (y por qué existe)

OpenCode (Rune) Desktop **ya trae un botón de micrófono** en el compositor de mensajes, pero no hace el reconocimiento por sí mismo: busca en la máquina un **servicio local de captura con la API de Hex** (la app de dictado de Anomaly). Si no lo encuentra, el botón no se activa.

La opción oficial es instalar [Hex](https://github.com/anomalyco/hex) completo: **151 MB** + modelos grandes, ventana, bandeja, historial, juntas, anotaciones... para dictar una frase con 6 GB de RAM es matar mosquitos con un cañón.

La idea fue **hablar exactamente el mismo contrato local** con un servicio diminuto apoyado en **tinyasr** (Rust, 36 MB de modelo, ~50 MB de RAM al dictar) que ya venía con `opencode-voicer`. Rune Desktop cree que habla con Hex; en realidad habla con un binario Rust de 495 KB.

### Cómo se encontró la pieza

1. **`strings` sobre `opencode-rune`** reveló `features/dictation/src/lib.rs`, `composer/dictation.rs`, `/dictations/` y `applications/anomaly.hex.desktop` → el dictado de Rune pasa por Hex.
2. **Leer `crates/hex-client`** en `anomalyco/opencode-rune`: `lib.rs` define `/capabilities`, `/dictations`, `/heartbeat`, `/partials`, `/finish`, `/cancel`, y `discovery()` indica `~/.local/share/hex/local-api.json` con `{"port": ..., "token": ...}`.
3. **Descartar**: `timoncool/opencode-voice-input` solo tiene binario Windows; `furqanahmadrao/dictator` ya no existe (404); `opencode-voice`/`opencode-voicer` cubren la TUI, no el botón del Desktop.
4. **Reutilizar** el sidecar Rust precompilado y el pack `en-es-it-pt` (español + inglés) de `opencode-voicer`, verificados por SHA-256. Cero compilación pesada.

---

## ¿Por qué Rust y sin crates?

La primera versión del puente era Python (~28 KB de script, 21 MB de RAM solo para el intérprete). Reescribirlo en Rust con **`std` nada más** (`[dependencies]` vacío) dio:

| | Python 3 | Rust (esta versión) |
| --- | --- | --- |
| Tamaño del puente | 28 KB + intérprete | **495 KB**, binario único |
| RAM del puente en reposo | ~21 MB | **~2,9 MB** |
| RAM total con sidecar en reposo | ~71 MB | **~6,4 MB** |
| RAM al dictar (modelo cargado) | ~100 MB | **~55 MB** |
| Dependencias | stdlib Python | ninguna (usa `curl`, `sha256sum`, `tar`, `gzip`, `setsid` del sistema) |
| Compilación | — | **~5,8 s** con `cargo build --release -j 2` |
| Formato / lint / tests | — | `cargo fmt --check`, `cargo clippy -- -D warnings`, **8 tests**, CI en GitHub Actions |

**Decisiones de diseño:**
- **Sin `tokio`/`axum`/`reqwest`:** el servidor es un `TcpListener` con un hilo por conexión y un parser HTTP mínimo; el tráfico es localhost, una petición a la vez y cuerpos <64 KB. Meter un runtime asíncrono habría sumado megabytes y minutos de compilación para cero beneficio.
- **Sin crate de JSON ni de SHA-256:** los mensajes son planos y de forma conocida (`json_util.rs` tiene ~120 líneas), y la verificación usa `sha256sum` del sistema. Menos superficie de error y build instantáneo.
- **Un hilo lector + `HashMap<u64, Sender>`** (`src/sidecar.rs`): el sidecar responde con un `id` elegido por nosotros, pero también emite `partial` sin id. El lector reparte cada evento a quien lo espera y difunde los `partial` a los suscriptores SSE.
- **Token aleatorio de `/dev/urandom`** y `local-api.json` con permisos `0600`: solo `127.0.0.1` puede activar el micrófono.
- **`--doctor`** hace una petición real a `/capabilities` para confirmar que Rune va a encontrar el servicio.

**TODO chiquito para vos** (en `src/main.rs`, arriba del todo): la función `default_language()` devuelve `"es"`. Cambiala a `"en"`, recompilá con `cargo build --release -j 2` y probá. *Pista:* `RUNE_DICTATION_LANGUAGE` la pisa sin recompilar, así que si la tenés seteada no vas a notar el cambio 😉

---

## Arquitectura y protocolo

Al arrancar, el binario abre un puerto efímero en `127.0.0.1`, genera un token con `/dev/urandom` y escribe atómicamente:

```json
// ~/.local/share/hex/local-api.json  (0600)
{"port": 36055, "token": "...", "apiVersion": "2"}
```

Rune Desktop lee ese archivo y usa los endpoints (todos con `Authorization: Bearer <token>`):

| Método y ruta | Qué hace |
| --- | --- |
| `GET /capabilities` | Anuncia `{"serviceCapture": true, "dictationPartials": true}` |
| `POST /dictations` | `{"source": "rune", "partials": true}` → `{"id": 1, "ownerToken": "..."}`; manda `{"cmd":"start","stream":true}` al sidecar |
| `POST /dictations/{id}/heartbeat` | Refresca el lease (caduca a los **10 s** sin latidos, igual que Hex) |
| `GET /dictations/{id}/partials` | SSE `data: {"stable": "...", "tentative": ""}` con las frases ya reconocidas |
| `POST /dictations/{id}/finish` | Manda `stop`, junta `partials` + texto final → `{"transcript": "..."}` |
| `POST /dictations/{id}/cancel` | Manda `cancel` al sidecar y libera el micrófono |

Las rutas `/dictations/{id}/*` exigen además `x-hex-dictation-token` para que otra app local no pueda cerrar la grabación ajena.

**Detalle importante del modo `stream: true`:** el sidecar emite `partial` por cada frase terminada y el `transcript` de `stop` devuelve **solo lo dicho después del último partial**. Por eso `finish` concatena `partials + transcript`.

---

## Instalación (un comando)

Requisitos: Linux x86_64 con AVX2, `curl`, `tar`, `zstd` y un micrófono. **No necesita `sudo` ni compilar nada** (aunque si el release no descarga, `install.sh` compila desde fuente con `cargo --release -j 2`).

```sh
curl -fsSL https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/v0.4.1/install.sh | sh
```

`install.sh` descarga el binario Rust `v0.4.1` verificando SHA-256 y tamaño, y le pasa `--install`. **El binario lo hace todo:**

1. **Desinstala Hex completo** si estaba instalado (usa su uninstaller oficial).
2. **Instala OpenCode (Rune) Desktop `0.0.0-dev-611`** si falta, verificando SHA-256 del `.tar.zst`.
3. **Instala el plugin de la TUI** (`opencode-voicer`) y deja `~/.config/opencode/cli.json` con `"language": "es"`, conservando otros plugins.
4. **Descarga y verifica** el sidecar Rust `v0.2.0`, `en-es-it-pt.tzf` y `silero_vad.onnx` (con mirror de respaldo).
5. **Se copia a `~/.local/bin/rune-dictation`**, crea el autostart y **arranca**, dejando `local-api.json` listo.

En cada login, el autostart llama a `rune-dictation --start`: solo verifica que los archivos existan y levanta el servicio en ~1 s.

Después **abrí o reiniciá OpenCode (Rune) Desktop** y usá el botón de micrófono del compositor. En la TUI, `/voice` también funciona.

### Calidad del proyecto

Para quien quiera revisar el código antes de confiar en el binario:

```sh
cargo fmt --check
cargo clippy --release --all-targets -- -D warnings
cargo test --release          # 8 tests unitarios
cargo build --release -j 2    # LTO completo, strip, panic=abort → 495 KB
```

`.github/workflows/ci.yml` corre todo eso en cada push/PR y además falla si el binario supera 600 KB. Cada release publica el binario con su SHA-256 verificado por `install.sh`.
### Compilar a mano

```sh
cargo build --release -j 2       # -j 2 para no agotar 6 GB de RAM
cp target/release/rune-dictation ~/.local/bin/rune-dictation
rune-dictation --install
```

### Comandos

```sh
rune-dictation --install   # setup completo (idempotente)
rune-dictation --start     # asegura motor + arranca en segundo plano (autostart)
rune-dictation --status    # dice si está corriendo y el PID
rune-dictation --version   # versión del binario
rune-dictation --doctor    # revisa binarios, modelos, autostart, endpoint y API
rune-dictation --stop      # detiene el puente y su sidecar, borra el endpoint
rune-dictation --uninstall          # desinstala (conserva modelos)
rune-dictation --uninstall --purge  # también borra modelos y sidecar
rune-dictation             # primer plano, para depurar (~/.local/state/rune-dictation/rune-dictation.log)
```

### Configuración

Variables de entorno (o editá las constantes arriba de `src/main.rs`): `RUNE_DICTATION_LANGUAGE`, `RUNE_DICTATION_IDLE_S` (segundos sin grabar antes de soltar el modelo de ~60 MB; default `60`), `RUNE_DICTATION_CACHE`, `RUNE_DICTATION_ASR`, `RUNE_DICTATION_VAD`, `RUNE_DICTATION_SIDECAR`, `RUNE_DICTATION_STATE`, `RUNE_DICTATION_ENDPOINT`, `RUNE_DICTATION_BIN_DIR`.

---

## Limitaciones conocidas

- Solo **Linux x86_64** (el sidecar precompilado es para esa arquitectura).
- Sin manejador de señales en Rust puro: si el proceso recibe `SIGTERM` directo (no vía `--stop`), `local-api.json` puede quedar stale; `--start` y `--doctor` lo detectan y limpian.
- El texto va al **compositor de Rune Desktop**; el pegado lo hace la propia app con sus permisos de Wayland/X11, así que no hacen falta `wl-clipboard` ni `wtype`.
- Un solo dictado a la vez (comparte el micrófono del sidecar, igual que Hex).
- Sin corrección gramatical ni reescritura con LLM (~5,2 % de error en español según FLEURS).

## Créditos y licencias

- Contrato de API y cliente: [`anomalyco/hex`](https://github.com/anomalyco/hex) y [`anomalyco/opencode-rune`](https://github.com/anomalyco/opencode-rune) (`crates/hex-client`).
- Sidecar Rust y binarios precompilados: [`alexpozdnyakof/opencode-voicer`](https://github.com/alexpozdnyakof/opencode-voicer).
- Motor de reconocimiento y modelos: [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) (GPL-3.0-or-later) y Silero VAD.

El código de este repositorio está bajo **MIT** (`LICENSE`); las dependencias ajenas conservan su licencia original.

Hecho por **a9y18qlte-dev** · 31-dic-2026.