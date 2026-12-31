# rune-dictation

**Dictado de voz local y muy ligero para el botón de micrófono de OpenCode (Rune) Desktop.**

~39 MB en disco · ~71 MB de RAM · sin ventana · sin servicios en la nube · sin API keys · sin `sudo`.

```
OpenCode (Rune) Desktop  ──(botón mic / atajo)──►  rune-dictation  ──(JSON-lines)──►  sidecar Rust (tinyasr)
        │                                            │                                     │
        └── lee ~/.local/share/hex/local-api.json ◄──┘                            micrófono + modelo local
```

---

## Qué es propio y qué es de terceros

**Este repo contiene una sola cosa creada acá: `rune-dictation`**, el puente local (~400 líneas de Python) que implementa la API de captura de Hex para que Rune Desktop lo use. El script también **orquesta** la instalación y configuración del resto, pero **no escribí ni mantengo esas herramientas**:

| Herramienta | Autor | Qué hace este script con ella |
| --- | --- | --- |
| OpenCode (Rune) Desktop | [`anomalyco/opencode-rune`](https://github.com/anomalyco/opencode-rune) | Descarga y verifica el release oficial si no está instalado |
| Plugin TUI + sidecar Rust | [`alexpozdnyakof/opencode-voicer`](https://github.com/alexpozdnyakof/opencode-voicer) | Instala el plugin y ejecuta el binario precompilado del sidecar |
| tinyasr + Silero VAD | [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr), [`snakers4/silero-vad`](https://github.com/snakers4/silero-vad) | Descarga y verifica los modelos |
| Contrato `/dictations` | [`anomalyco/hex`](https://github.com/anomalyco/hex) + `crates/hex-client` | Es la interfaz que implementa el puente |
| Hex (app completa) | `anomalyco` | La **desinstala** si estaba, porque el puente la reemplaza |

La licencia MIT de este repo cubre **solo el código del puente**; cada dependencia ajena conserva su licencia original (el sidecar y los modelos tinyasr son GPL-3.0-or-later y corren como proceso separado).

---

## La idea (y por qué existe)

OpenCode (Rune) Desktop **ya trae un botón de micrófono** en el compositor de mensajes, pero no hace el reconocimiento por sí mismo: busca en la máquina un **servicio local de captura con la API de Hex** (la app de dictado de Anomaly). Si no encuentra ese servicio, el botón no se activa.

La opción oficial es instalar [Hex](https://github.com/anomalyco/hex) completo. El problema: es una aplicación de **151 MB** que además descarga modelos grandes, abre ventana, bandeja, historial, juntas, anotaciones... para alguien con 6 GB de RAM y ganas de dictar una frase en el chat, es matar mosquitos con un cañón.

La idea fue **engañarle limpiamente a Rune Desktop**: escribir un servicio mínimo que hable exactamente el mismo contrato HTTP local que espera el botón de micrófono, pero apoyado en el motor de reconocimiento **tinyasr** (Rust, 36 MB de modelo, ~50 MB de RAM) que ya venía con el plugin de voz para la TUI `opencode-voicer`.

Rune Desktop cree que habla con Hex; en realidad habla con un solo script Python y un binario Rust de 1,5 MB. **Y ese mismo script instala todo el ecosistema**: quita Hex, deja Rune Desktop, el plugin de la TUI, descarga y verifica los modelos y arranca el servicio.

### Cómo se encontró la pieza

1. **Mirar el binario instalado**, no adivinar: `strings` sobre `opencode-rune` mostró `features/dictation/src/lib.rs`, `apps/desktop/src/session/composer/dictation.rs`, `/dictations/` y `applications/anomaly.hex.desktop`. Eso reveló que el dictado de Rune pasa por Hex.
2. **Leer el código del cliente** en `anomalyco/opencode-rune`, crate `crates/hex-client`:
   - `lib.rs` define la API de captura (`/capabilities`, `/dictations`, `/heartbeat`, `/partials`, `/finish`, `/cancel`).
   - `discovery(support)` devuelve el archivo `local-api.json` (o `SEER_HEX`), con `{"port": ..., "token": ...}`.
   - `installed.rs` muestra cómo detectar la instalación en Linux.
3. **Descartar alternativas**:
   - `timoncool/opencode-voice-input` habla esa misma API pero solo tiene binario para **Windows**.
   - `furqanahmadrao/dictator` aparecía en búsquedas pero el repo ya **no existe** (404).
   - `opencode-voice` / `opencode-voicer` funcionan muy bien en la **TUI**, pero no activan el botón nativo del Desktop.
4. **Reutilizar lo ya instalado**: `alexpozdnyakof/opencode-voicer` trae un sidecar en Rust compilado para Linux x64 y el modelo tinyasr con **español + inglés** (`en-es-it-pt.tzf`, 36 MB) verificado por SHA-256. No había que compilar nada ni descargar un modelo nuevo.

### Por qué Python para el puente y Rust para el reconocimiento

| Capa | Elección | Por qué |
| --- | --- | --- |
| Servidor HTTP + instalación | Python 3 (solo biblioteca estándar) | Un archivo, cero dependencias pip, ~20 MB de RAM; la carga pesada está en el audio, no en el HTTP |
| Audio + ASR | `opencode-voicer-sidecar` (Rust + tinyasr) | Ya compilado para Linux, captura el micrófono con `cpal` y transcribe en local; descarga el modelo a los 5 min de inactividad |
| Transporte | `127.0.0.1` efímero + token Bearer aleatorio | Nadie de la red puede activar tu micrófono; el token se escribe en `local-api.json` con permisos `0600` |

**Comparación con instalar Hex completo:**

| | Hex 3.9.1 | rune-dictation |
| --- | --- | --- |
| Binario + modelo base | 151 MB + modelos grandes | **39 MB** total |
| RAM en reposo | app + ventana + bandeja + motor | **~71 MB** (21 MB Python + 50 MB Rust) |
| Ventana / bandeja / historial | sí | no |
| Activación del mic en Rune Desktop | sí | sí (misma API) |
| Instalación | script + paquetes extra (`wl-clipboard`, `wtype`, `openblas`) | un script, sin `sudo` |

---

## Arquitectura y protocolo

Al arrancar, el servicio abre un puerto efímero en `127.0.0.1`, genera un token con `secrets.token_urlsafe(32)` y escribe atómicamente:

```json
// ~/.local/share/hex/local-api.json  (0600)
{"port": 34291, "token": "...", "apiVersion": "2"}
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

**Detalle importante del modo `stream: true`:** con ese modo el sidecar emite `partial` por cada frase terminada y el evento `transcript` de `stop` devuelve **solo lo dicho después del último partial**. Por eso `finish` concatena `partials + transcript`; si no, se perdería la primera parte de frases largas.

El sidecar recibe al arrancar:

```json
{"cmd": "load", "asr_path": ".../en-es-it-pt.tzf", "vad_path": ".../silero_vad.onnx", "language": "es", "idle_s": 300}
```

y descarga el modelo de memoria tras 5 minutos sin grabar, para no consumir RAM de más.

---

## Instalación (un comando: el script instala y configura lo ajeno)

Requisitos: Linux x86_64 con AVX2, Python 3, `curl`, `tar`, `zstd` y un micrófono. **No necesita `sudo`, ni compilar Rust, ni instalar nada a mano.**

```sh
curl -fsSL https://raw.githubusercontent.com/a9y18qlte-dev/rune-dictation/main/install.sh | sh
```

`install.sh` es solo un lanzador de ~20 líneas: descarga **un único script**, `rune-dictation`, y le pasa `--install`. **El script se encarga de todo el setup (instalando y configurando herramientas ajenas):**

1. **Desinstala Hex completo** si estaba instalado (usa su uninstaller oficial), porque este puente lo reemplaza y pesa ~40 MB en vez de 151 MB + modelos grandes.
2. **Instala OpenCode (Rune) Desktop `0.0.0-dev-611`** si no está: descarga el `.tar.zst` oficial verificando SHA-256, extrae en `~/.local/opt/`, crea el enlace `~/.local/bin/opencode-rune`, el `.desktop` y los iconos.
3. **Instala el plugin de voz para la TUI** (`opencode-voicer`) y configura `~/.config/opencode/cli.json` con `"language": "es"`, conservando cualquier otro plugin que ya tengas.
4. **Se copia a `~/.local/bin/rune-dictation`** y descarga/verifica por tamaño + SHA-256 el sidecar Rust `v0.2.0`, `en-es-it-pt.tzf` y `silero_vad.onnx` (con mirror de respaldo). Nada se ejecuta sin coincidir el checksum.
5. **Crea el autostart** `~/.config/autostart/rune-dictation.desktop` y **arranca el servicio**, dejando `~/.local/share/hex/local-api.json` listo.

A partir de ahí, en cada login el autostart llama a `rune-dictation --start`, que solo comprueba que los archivos existan y levanta el servicio en ~1 s (sin red si ya está todo descargado).

Después **abrí o reiniciá OpenCode (Rune) Desktop** y usá el botón de micrófono del compositor. En la TUI, `/voice` también funciona.

### Comandos

```sh
rune-dictation --install   # el setup completo (idempotente)
rune-dictation --start     # asegura motor + arranca en segundo plano (lo usa el autostart)
rune-dictation --status    # dice si está corriendo y el PID
rune-dictation --doctor    # revisa binarios, modelos, autostart, endpoint y API
rune-dictation --stop      # detiene, borra el endpoint y cierra el sidecar
rune-dictation --uninstall # desinstala todo (agregá --purge para borrar modelos)
rune-dictation             # primer plano, para depurar (~/.local/state/rune-dictation/rune-dictation.log)
```

### Configuración

Editá `LANGUAGE` en `~/.local/bin/rune-dictation` o pasá la variable de entorno:

```sh
RUNE_DICTATION_LANGUAGE=en rune-dictation --start
```

El pack `en-es-it-pt` reconoce **español, inglés, italiano y portugués**. Si querés otro idioma, cambiá también `RUNE_DICTATION_ASR` al `.tzf` correspondiente del catálogo de tinyasr. Otras variables: `RUNE_DICTATION_CACHE`, `RUNE_DICTATION_SIDECAR`, `RUNE_DICTATION_VAD`, `RUNE_DICTATION_STATE`, `RUNE_DICTATION_ENDPOINT`, `RUNE_DICTATION_BIN_DIR`.

### Verificación manual de la API

```sh
python3 - <<'PY'
import json, pathlib, urllib.request
ep = json.loads(pathlib.Path.home().joinpath(".local/share/hex/local-api.json").read_text())
req = urllib.request.Request(f"http://127.0.0.1:{ep['port']}/capabilities",
                             headers={"Authorization": f"Bearer {ep['token']}"})
print(json.load(urllib.request.urlopen(req)))
PY
```

Debe devolver `{"serviceCapture": true, "dictationPartials": true, "apiVersion": "2"}`.

### Desinstalación

```sh
rune-dictation --uninstall             # o: sh install.sh uninstall
rune-dictation --uninstall --purge     # también borra los 39 MB de modelos y sidecar
```

---

## Limitaciones conocidas

- Solo **Linux x86_64** (el sidecar precompilado es para esa arquitectura).
- El texto va al **compositor de Rune Desktop**; el pegado en la ventana lo hace la propia app con sus permisos de Wayland/X11, así que este proyecto no necesita `wl-clipboard` ni `wtype`.
- Un solo dictado a la vez (comparte el micrófono del sidecar, igual que Hex).
- Sin corrección gramatical ni reescritura con LLM: sale tal como lo entiende tinyasr (~5,2 % de error en español según FLEURS).
- No reemplaza al plugin de la TUI; lo **instala y configura** como parte del setup: uno para el Desktop, otro para la terminal.

## Créditos y licencias

- Contrato de API y cliente: [`anomalyco/hex`](https://github.com/anomalyco/hex) y [`anomalyco/opencode-rune`](https://github.com/anomalyco/opencode-rune) (`crates/hex-client`).
- Sidecar Rust y binarios precompilados: [`alexpozdnyakof/opencode-voicer`](https://github.com/alexpozdnyakof/opencode-voicer).
- Motor de reconocimiento y modelos: [`dkaraush/tinyasr`](https://github.com/dkaraush/tinyasr) (GPL-3.0-or-later) y Silero VAD.

El código de este repositorio está bajo **MIT** (`LICENSE`). Las dependencias de terceros conservan sus propias licencias: el sidecar y los modelos tinyasr son GPL-3.0-or-later y se ejecutan como proceso separado.

Hecho por **a9y18qlte-dev** · 31-dic-2026.