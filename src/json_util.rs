//! Utilidades JSON mínimas (sin crates externos).
//! Los mensajes del sidecar y los de `hex-client` son planos y known-shape,
//! así que no necesitamos un parser completo: menos código, binario más chico.

/// Escapa una cadena para meterla entre comillas en JSON.
pub fn escape(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c if (c as u32) < 0x20 => out.push_str(&format!("\\u{:04x}", c as u32)),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Lee `{"clave": "valor"}` de un JSON plano, decodificando escapes básicos.
pub fn field_str(json: &str, key: &str) -> Option<String> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let rest = json[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let rest = rest.strip_prefix('"')?;
    let mut out = String::new();
    let mut chars = rest.chars();
    while let Some(c) = chars.next() {
        match c {
            '"' => return Some(out),
            '\\' => match chars.next()? {
                '"' => out.push('"'),
                '\\' => out.push('\\'),
                'n' => out.push('\n'),
                'r' => out.push('\r'),
                't' => out.push('\t'),
                'u' => {
                    let hex: String = chars.by_ref().take(4).collect();
                    if let Ok(code) = u32::from_str_radix(&hex, 16) {
                        if let Some(ch) = char::from_u32(code) {
                            out.push(ch);
                        }
                    }
                }
                other => out.push(other),
            },
            c => out.push(c),
        }
    }
    None
}

pub fn field_u64(json: &str, key: &str) -> Option<u64> {
    let needle = format!("\"{}\"", key);
    let pos = json.find(&needle)?;
    let rest = json[pos + needle.len()..].trim_start();
    let rest = rest.strip_prefix(':')?.trim_start();
    let digits: String = rest.chars().take_while(|c| c.is_ascii_digit()).collect();
    digits.parse().ok()
}

/// Busca una cabecera HTTP sin distinguir mayúsculas.
pub fn header_val(headers: &str, name: &str) -> Option<String> {
    for line in headers.lines() {
        let Some((k, v)) = line.split_once(':') else {
            continue;
        };
        if k.trim().eq_ignore_ascii_case(name) {
            return Some(v.trim().to_string());
        }
    }
    None
}

/// Reemplaza/agrega `entry` dentro del array `"plugins"` de cli.json,
/// conservando los demás plugins y el resto del archivo.
pub fn ensure_plugin_in_cli_json(text: &str, entry: &str) -> String {
    let key = "\"plugins\"";
    let Some(kpos) = text.find(key) else {
        // Sin archivo previo: creamos la estructura mínima.
        return format!("{{\n  \"$schema\": \"https://opencode.ai/v2/cli.json\",\n  \"plugins\": [\n    {}\n  ]\n}}\n", entry);
    };
    let Some(bopen) = text[kpos + key.len()..].find('[') else {
        return text.to_string();
    };
    let open = kpos + key.len() + bopen;

    // Recorremos hasta el ']' de profundidad 0, respetando cadenas y escapes.
    let mut depth = 0usize;
    let mut in_str = false;
    let mut escaped = false;
    let mut close = None;
    for (i, c) in text[open..].char_indices() {
        let abs = open + i;
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '[' => depth += 1,
            ']' => {
                depth -= 1;
                if depth == 0 {
                    close = Some(abs);
                    break;
                }
            }
            _ => {}
        }
    }
    let Some(close) = close else {
        return text.to_string();
    };

    // Partimos el contenido del array en elementos de profundidad 0.
    let inner = &text[open + 1..close];
    let mut items = Vec::new();
    let mut start = 0usize;
    depth = 0;
    in_str = false;
    escaped = false;
    for (i, c) in inner.char_indices() {
        if in_str {
            if escaped {
                escaped = false;
            } else if c == '\\' {
                escaped = true;
            } else if c == '"' {
                in_str = false;
            }
            continue;
        }
        match c {
            '"' => in_str = true,
            '[' | '{' => depth += 1,
            ']' | '}' => depth = depth.saturating_sub(1),
            ',' if depth == 0 => {
                let part = inner[start..i].trim();
                if !part.is_empty() && !part.contains("opencode-voicer") {
                    items.push(part.to_string());
                }
                start = i + 1;
            }
            _ => {}
        }
    }
    let last = inner[start..].trim();
    if !last.is_empty() && !last.contains("opencode-voicer") {
        items.push(last.to_string());
    }
    items.push(entry.to_string());

    let body = items
        .iter()
        .map(|s| format!("    {}", s))
        .collect::<Vec<_>>()
        .join(",\n");
    let has_schema = text.contains("\"$schema\"");
    let schema_line = if has_schema {
        ""
    } else {
        "  \"$schema\": \"https://opencode.ai/v2/cli.json\",\n"
    };
    // Si el archivo tiene más claves además de plugins, mantenemos el prefijo hasta `"plugins"`.
    let prefix = if text[..kpos].trim().trim_end_matches('{').trim().is_empty() {
        "{\n".to_string()
    } else {
        text[..kpos].to_string()
    };
    let suffix = &text[close + 1..];
    format!(
        "{}{}  \"plugins\": [\n{}\n  ]\n{}",
        prefix,
        schema_line,
        body,
        suffix.trim_start()
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn escape_special_chars() {
        assert_eq!(
            escape("hola \"mundo\"\n\\"),
            "\"hola \\\"mundo\\\"\\n\\\\\""
        );
    }

    #[test]
    fn field_str_basic_and_escaped() {
        assert_eq!(
            field_str(r#"{"event":"partial","text":"hola \"luis\""}"#, "text").as_deref(),
            Some("hola \"luis\"")
        );
        assert_eq!(
            field_str(r#"{"event":"ready"}"#, "event").as_deref(),
            Some("ready")
        );
        assert_eq!(field_str(r#"{"event":"ready"}"#, "missing"), None);
    }

    #[test]
    fn field_u64_basic() {
        assert_eq!(
            field_u64(r#"{"port":41749,"apiVersion":"2"}"#, "port"),
            Some(41749)
        );
    }

    #[test]
    fn header_val_skips_request_line_and_ignores_case() {
        let head =
            "GET /capabilities HTTP/1.1\r\nHost: 127.0.0.1\r\nAuthorization: Bearer abc123\r\n";
        assert_eq!(
            header_val(head, "authorization").as_deref(),
            Some("Bearer abc123")
        );
        assert_eq!(header_val(head, "HOST").as_deref(), Some("127.0.0.1"));
        assert_eq!(header_val(head, "x-missing"), None);
    }

    #[test]
    fn cli_json_from_scratch() {
        let out = ensure_plugin_in_cli_json("", "{\"package\":\"opencode-voicer\"}");
        assert!(out.contains("\"plugins\""));
        assert!(out.contains("opencode-voicer"));
        assert!(out.contains("$schema"));
    }

    #[test]
    fn cli_json_preserves_other_plugins_and_replaces_ours() {
        let orig = r#"{
  "$schema": "https://opencode.ai/v2/cli.json",
  "plugins": [
    "otro-plugin",
    {"package": "opencode-voicer", "options": {"language": "ru"}}
  ]
}"#;
        let out = ensure_plugin_in_cli_json(
            orig,
            "{\"package\":\"opencode-voicer\",\"options\":{\"language\":\"es\"}}",
        );
        assert!(out.contains("otro-plugin"), "debe conservar otros plugins");
        assert_eq!(
            out.matches("opencode-voicer").count(),
            1,
            "no debe duplicar el nuestro"
        );
        assert!(out.contains("\"es\""));
        // Debe seguir siendo JSON válido
        assert!(out.contains("\"plugins\": ["));
    }
}
