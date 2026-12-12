//! REA-style reverse-engineering helpers. Read-only static analysis; nothing is executed.
//! Every result carries `evidence` and `limitations` so conclusions can be checked.

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use goblin::Object;
use regex::Regex;
use rsch_core::tool::arg_str;
use rsch_core::{Risk, Tool, ToolContext, ToolSpec};
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

const MAX_FILE: u64 = 512 * 1024 * 1024;

pub struct ReaTool;

#[async_trait]
impl Tool for ReaTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "rea".into(),
            description: "Static reverse-engineering helper for files in the workspace. Actions: inspect (format, arch, entry point, sections, linked libraries, SHA-256), strings (printable strings plus extracted URLs), asar_list (list an Electron app.asar archive). Never executes the target.".into(),
            parameters: json!({"type":"object","properties":{
                "action":{"type":"string","enum":["inspect","strings","asar_list"]},
                "path":{"type":"string"},
                "min_len":{"type":"integer"},
                "filter":{"type":"string"},
                "limit":{"type":"integer"}
            },"required":["action","path"]}),
            plugin: Some("rea".into()),
            risk: Risk::Read,
        }
    }

    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let path = ctx.resolve(arg_str(&args, "path")?)?;
        let action = arg_str(&args, "action")?.to_string();
        let rel = ctx.rel(&path);
        let meta = std::fs::metadata(&path)?;
        if !meta.is_file() {
            bail!("not a file: {rel}");
        }
        if meta.len() > MAX_FILE {
            bail!("file too large to analyse ({} bytes)", meta.len());
        }
        let bytes = tokio::fs::read(&path).await?;
        let out = tokio::task::spawn_blocking(move || match action.as_str() {
            "inspect" => inspect(&rel, &bytes),
            "strings" => {
                let min = args
                    .get("min_len")
                    .and_then(Value::as_u64)
                    .unwrap_or(6)
                    .clamp(3, 64) as usize;
                let limit = args
                    .get("limit")
                    .and_then(Value::as_u64)
                    .unwrap_or(200)
                    .clamp(1, 2000) as usize;
                Ok(strings(
                    &rel,
                    &bytes,
                    min,
                    limit,
                    args.get("filter").and_then(Value::as_str),
                ))
            }
            "asar_list" => asar_list(&rel, &bytes),
            other => Err(anyhow!("unknown action '{other}'")),
        })
        .await??;
        Ok(serde_json::to_string_pretty(&out)?)
    }
}

fn sha256(b: &[u8]) -> String {
    Sha256::digest(b)
        .iter()
        .map(|x| format!("{x:02x}"))
        .collect()
}

fn magic(b: &[u8]) -> &'static str {
    match b {
        [0x7f, b'E', b'L', b'F', ..] => "ELF",
        [b'M', b'Z', ..] => "PE/DOS",
        [0xfe, 0xed, 0xfa, 0xce | 0xcf, ..] | [0xce | 0xcf, 0xfa, 0xed, 0xfe, ..] => "Mach-O",
        [0xca, 0xfe, 0xba, 0xbe, ..] => "Mach-O universal or Java class",
        [b'P', b'K', 3, 4, ..] => "ZIP (jar, apk, docx, etc.)",
        [0, b'a', b's', b'm', ..] => "WebAssembly",
        [b'%', b'P', b'D', b'F', ..] => "PDF",
        [b'#', b'!', ..] => "script (shebang)",
        [0x1f, 0x8b, ..] => "gzip",
        _ if asar_header_len(b).is_some() => "Electron asar archive",
        _ => "unknown",
    }
}

fn inspect(rel: &str, b: &[u8]) -> Result<Value> {
    let mut v = json!({
        "path": rel, "size": b.len(), "sha256": sha256(b), "magic": magic(b),
        "evidence": ["file magic bytes", "parsed executable headers (goblin)"],
        "limitations": ["static analysis only; the file was not executed or disassembled", "stripped binaries have few symbols"],
    });
    match Object::parse(b) {
        Ok(Object::Elf(e)) => {
            let libs: Vec<&str> = e.libraries.to_vec();
            let secs: Vec<Value> = e
                .section_headers
                .iter()
                .map(|s| json!({"name":e.shdr_strtab.get_at(s.sh_name).unwrap_or("?"),"size":s.sh_size}))
                .collect();
            v["format"] = json!({
                "kind":"ELF","bits":if e.is_64 {64} else {32},"little_endian":e.little_endian,
                "machine":goblin::elf::header::machine_to_str(e.header.e_machine),
                "type":goblin::elf::header::et_to_str(e.header.e_type),
                "entry":format!("{:#x}",e.entry),"interpreter":e.interpreter,
                "libraries":libs,"symbols":e.syms.len(),"dynamic_symbols":e.dynsyms.len(),"sections":secs
            });
        }
        Ok(Object::PE(p)) => {
            let secs: Vec<Value> = p
                .sections
                .iter()
                .map(|s| json!({"name":s.name().unwrap_or("?"),"size":s.virtual_size}))
                .collect();
            v["format"] = json!({
                "kind":"PE","bits":if p.is_64 {64} else {32},"is_dll":p.is_lib,"entry":format!("{:#x}",p.entry),
                "libraries":p.libraries,"imports":p.imports.len(),"exports":p.exports.len(),"sections":secs
            });
        }
        Ok(Object::Mach(goblin::mach::Mach::Binary(m))) => {
            v["format"] = json!({"kind":"Mach-O","entry":format!("{:#x}",m.entry),"libraries":m.libs,"segments":m.segments.len()});
        }
        Ok(Object::Mach(goblin::mach::Mach::Fat(f))) => {
            v["format"] = json!({"kind":"Mach-O universal","architectures":f.arches().map(|a| a.len()).unwrap_or(0)});
        }
        _ => {
            v["format"] = json!({"kind":"not a recognised executable","note":"try the strings or asar_list actions"});
        }
    }
    Ok(v)
}

fn strings(rel: &str, b: &[u8], min: usize, limit: usize, filter: Option<&str>) -> Value {
    let mut found = vec![];
    let mut cur = String::new();
    let flush = |cur: &mut String, found: &mut Vec<String>| {
        if cur.len() >= min {
            found.push(std::mem::take(cur));
        } else {
            cur.clear();
        }
    };
    for &c in b {
        if (0x20..0x7f).contains(&c) || c == b'\t' {
            cur.push(c as char);
        } else {
            flush(&mut cur, &mut found);
        }
    }
    flush(&mut cur, &mut found);
    let url_re = Regex::new(r#"https?://[^\s"'<>\\)]+"#).unwrap();
    let mut urls: Vec<String> = found
        .iter()
        .flat_map(|s| url_re.find_iter(s).map(|m| m.as_str().to_string()))
        .collect();
    urls.sort();
    urls.dedup();
    let total = found.len();
    let shown: Vec<&String> = found
        .iter()
        .filter(|s| filter.is_none_or(|f| s.contains(f)))
        .take(limit)
        .collect();
    json!({
        "path": rel, "total_strings": total, "returned": shown.len(), "strings": shown,
        "urls": urls.into_iter().take(100).collect::<Vec<_>>(),
        "evidence": ["printable ASCII runs in the raw bytes"],
        "limitations": ["UTF-16 and compressed or encrypted strings are not found", "a string's presence does not prove it is used"],
    })
}

/// Electron asar layout: u32 4, u32 header size, u32 pickle payload size, u32 JSON length, JSON.
fn asar_header_len(b: &[u8]) -> Option<usize> {
    if b.len() < 16 || u32::from_le_bytes(b[0..4].try_into().ok()?) != 4 {
        return None;
    }
    let n = u32::from_le_bytes(b[12..16].try_into().ok()?) as usize;
    (n > 0 && 16 + n <= b.len() && b[16] == b'{').then_some(n)
}

fn asar_list(rel: &str, b: &[u8]) -> Result<Value> {
    let n = asar_header_len(b).ok_or_else(|| anyhow!("not an asar archive"))?;
    let header: Value = serde_json::from_slice(&b[16..16 + n])?;
    let mut files = vec![];
    fn walk(prefix: &str, node: &Value, out: &mut Vec<Value>) {
        if let Some(children) = node.get("files").and_then(Value::as_object) {
            for (k, v) in children {
                walk(&format!("{prefix}{k}/"), v, out);
            }
        } else {
            out.push(json!({"path":prefix.trim_end_matches('/'),"size":node["size"],"unpacked":node["unpacked"].as_bool().unwrap_or(false)}));
        }
    }
    walk("", &header, &mut files);
    let total = files.len();
    files.truncate(2000);
    Ok(json!({
        "path": rel, "file_count": total, "files": files,
        "evidence": ["asar JSON header"],
        "limitations": ["file contents were not extracted", "listing is capped at 2000 entries"],
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_asar() -> Vec<u8> {
        let json = br#"{"files":{"main.js":{"size":10,"offset":"0"},"lib":{"files":{"a.js":{"size":3,"offset":"10"}}}}}"#;
        let mut v = vec![];
        v.extend(4u32.to_le_bytes());
        v.extend(((json.len() + 8) as u32).to_le_bytes());
        v.extend(((json.len() + 4) as u32).to_le_bytes());
        v.extend((json.len() as u32).to_le_bytes());
        v.extend(json);
        v
    }

    #[test]
    fn asar_listing_flattens_tree() {
        let v = asar_list("app.asar", &make_asar()).unwrap();
        assert_eq!(v["file_count"], 2);
        let paths: Vec<_> = v["files"]
            .as_array()
            .unwrap()
            .iter()
            .map(|f| f["path"].as_str().unwrap().to_string())
            .collect();
        assert!(paths.contains(&"lib/a.js".to_string()) && paths.contains(&"main.js".to_string()));
    }

    #[test]
    fn strings_extracts_urls_and_filters() {
        let mut data = vec![0u8, 1, 2];
        data.extend(b"https://api.example.com/v1/users");
        data.extend([0, 0]);
        data.extend(b"hello world");
        let v = strings("x", &data, 6, 10, Some("hello"));
        assert_eq!(v["returned"], 1);
        assert_eq!(v["urls"][0], "https://api.example.com/v1/users");
    }

    #[test]
    fn inspect_real_elf_if_present() {
        if let Ok(b) = std::fs::read("/bin/sh") {
            let v = inspect("sh", &b).unwrap();
            if v["magic"] == "ELF" {
                assert_eq!(v["format"]["kind"], "ELF");
                assert!(v["sha256"].as_str().unwrap().len() == 64);
            }
        }
    }

    #[test]
    fn inspect_unknown_data() {
        let v = inspect("x", b"just text").unwrap();
        assert_eq!(v["magic"], "unknown");
    }
}
