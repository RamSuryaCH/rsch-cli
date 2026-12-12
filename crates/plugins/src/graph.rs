//! Graphify-style code knowledge graph, built locally with no model and no network.
//! Nodes are files and symbols. Edges are `defines` (parsed from source), `imports` and
//! `references`. Each edge says whether it was `extracted` (unambiguous) or `inferred`
//! (name matching), so a reader knows how far to trust it.

use anyhow::{anyhow, bail, Result};
use async_trait::async_trait;
use regex::Regex;
use rsch_core::tool::arg_str;
use rsch_core::{Risk, Tool, ToolContext, ToolSpec};
use serde_json::{json, Value};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::Path;

const MAX_FILES: usize = 5000;
const MAX_FILE_BYTES: u64 = 512 * 1024;

#[derive(Debug, Clone)]
pub struct Node {
    pub kind: &'static str,
    pub label: String,
    pub file: String,
    pub line: usize,
}

#[derive(Debug, Clone)]
pub struct Edge {
    pub from: usize,
    pub to: usize,
    pub kind: &'static str,
    pub confidence: &'static str,
}

#[derive(Default)]
pub struct Graph {
    pub nodes: Vec<Node>,
    pub edges: Vec<Edge>,
    pub truncated: bool,
}

fn lang(path: &str) -> Option<&'static str> {
    match path.rsplit_once('.')?.1 {
        "rs" => Some("rust"),
        "go" => Some("go"),
        "py" => Some("python"),
        "js" | "jsx" | "mjs" | "cjs" | "ts" | "tsx" => Some("js"),
        "java" | "kt" => Some("java"),
        _ => None,
    }
}

struct Patterns {
    def: Regex,
    import: Regex,
}

fn patterns(l: &str) -> Patterns {
    let (d, i) = match l {
        "rust" => (
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?(?:unsafe\s+)?(?:fn|struct|enum|trait|type|const|static|mod)\s+([A-Za-z_]\w*)",
            r"^\s*(?:pub(?:\([^)]*\))?\s+)?(?:use|mod)\s+([\w:]+)",
        ),
        "go" => (
            r"^(?:func\s+(?:\([^)]*\)\s*)?|type\s+)(\w+)",
            r#"^\s*(?:import\s+)?(?:\w+\s+)?"([\w./\-]+)"\s*$"#,
        ),
        "python" => (
            r"^\s*(?:async\s+)?(?:def|class)\s+(\w+)",
            r"^\s*(?:from\s+([\w.]+)\s+import|import\s+([\w.]+))",
        ),
        "js" => (
            r"^\s*(?:export\s+)?(?:default\s+)?(?:async\s+)?(?:function\*?|class|interface|type|enum|const)\s+(\w+)",
            r#"(?:from\s*|require\(\s*|import\s*)['"]([^'"]+)['"]"#,
        ),
        _ => (
            r"^\s*(?:(?:public|private|protected|static|final|abstract|open|data)\s+)*(?:class|interface|enum|object|fun)\s+(\w+)",
            r"^\s*import\s+(?:static\s+)?([\w.]+)",
        ),
    };
    Patterns {
        def: Regex::new(d).unwrap(),
        import: Regex::new(i).unwrap(),
    }
}

fn stem(p: &str) -> &str {
    let name = p.rsplit('/').next().unwrap_or(p);
    name.rsplit_once('.').map(|x| x.0).unwrap_or(name)
}

impl Graph {
    pub fn build(root: &Path) -> Graph {
        let mut g = Graph::default();
        let mut files: Vec<(String, &'static str, String)> = vec![];
        for e in ignore::WalkBuilder::new(root).build().flatten() {
            if !e.file_type().is_some_and(|t| t.is_file()) {
                continue;
            }
            let rel = e
                .path()
                .strip_prefix(root)
                .unwrap_or(e.path())
                .to_string_lossy()
                .replace('\\', "/");
            let Some(l) = lang(&rel) else { continue };
            if e.metadata()
                .map(|m| m.len() > MAX_FILE_BYTES)
                .unwrap_or(true)
            {
                continue;
            }
            let Ok(text) = std::fs::read_to_string(e.path()) else {
                continue;
            };
            if files.len() >= MAX_FILES {
                g.truncated = true;
                break;
            }
            files.push((rel, l, text));
        }
        files.sort_by(|a, b| a.0.cmp(&b.0));

        let mut by_stem: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_dir: HashMap<&str, Vec<usize>> = HashMap::new();
        for (i, (rel, _, _)) in files.iter().enumerate() {
            g.nodes.push(Node {
                kind: "file",
                label: rel.clone(),
                file: rel.clone(),
                line: 0,
            });
            by_stem
                .entry(format!("{}:{}", files[i].1, stem(rel)))
                .or_default()
                .push(i);
            if let Some((dir, _)) = rel.rsplit_once('/') {
                by_dir
                    .entry(dir.rsplit('/').next().unwrap_or(dir))
                    .or_default()
                    .push(i);
            }
        }

        let mut seen: HashSet<(usize, usize, &'static str)> = HashSet::new();
        let mut add =
            |g: &mut Graph, from: usize, to: usize, kind: &'static str, conf: &'static str| {
                if from != to && seen.insert((from, to, kind)) {
                    g.edges.push(Edge {
                        from,
                        to,
                        kind,
                        confidence: conf,
                    });
                }
            };

        let mut by_name: HashMap<String, Vec<usize>> = HashMap::new();
        let mut raw_imports: Vec<(usize, &'static str, String)> = vec![];
        for (fi, (rel, l, text)) in files.iter().enumerate() {
            let p = patterns(l);
            for (n, line) in text.lines().enumerate() {
                if let Some(c) = p.def.captures(line) {
                    let name = c[1].to_string();
                    let si = g.nodes.len();
                    g.nodes.push(Node {
                        kind: "symbol",
                        label: name.clone(),
                        file: rel.clone(),
                        line: n + 1,
                    });
                    add(&mut g, fi, si, "defines", "extracted");
                    by_name.entry(name).or_default().push(si);
                }
                if let Some(c) = p.import.captures(line) {
                    if let Some(m) = c.iter().skip(1).flatten().next() {
                        raw_imports.push((fi, l, m.as_str().to_string()));
                    }
                }
            }
        }

        for (fi, l, imp) in raw_imports {
            let cands: Vec<usize> = match l {
                "rust" | "python" | "java" => {
                    let sep = if l == "rust" { "::" } else { "." };
                    let parts: Vec<&str> = imp.split(sep).collect();
                    parts
                        .into_iter()
                        .rev()
                        .filter(|s| {
                            !s.is_empty()
                                && ![
                                    "crate", "self", "super", "std", "core", "alloc", "mod", "lib",
                                    "main",
                                ]
                                .contains(s)
                        })
                        .find_map(|s| by_stem.get(&format!("{l}:{s}")).cloned())
                        .unwrap_or_default()
                }
                "js" if imp.starts_with('.') => by_stem
                    .get(&format!("js:{}", stem(&imp)))
                    .cloned()
                    .unwrap_or_default(),
                "go" => by_dir
                    .get(imp.rsplit('/').next().unwrap_or(""))
                    .cloned()
                    .unwrap_or_default(),
                _ => vec![],
            };
            let cands: Vec<usize> = cands
                .into_iter()
                .filter(|c| {
                    *c != fi
                        && !files[*c].0.ends_with("_test.go")
                        && !files[*c].0.ends_with("_test.py")
                })
                .take(5)
                .collect();
            let conf = if cands.len() == 1 {
                "extracted"
            } else {
                "inferred"
            };
            for c in cands {
                add(&mut g, fi, c, "imports", conf);
            }
        }

        let ident = Regex::new(r"[A-Za-z_][A-Za-z0-9_]{3,}").unwrap();
        for (fi, (_, _, text)) in files.iter().enumerate() {
            let words: HashSet<&str> = ident.find_iter(text).map(|m| m.as_str()).collect();
            let mut n = 0;
            for w in words {
                let Some(defs) = by_name.get(w) else { continue };
                if defs.len() > 3 {
                    continue;
                }
                for &si in defs {
                    if g.nodes[si].file != g.nodes[fi].file
                        && lang(&g.nodes[si].file) == Some(files[fi].1)
                        && n < 50
                    {
                        add(&mut g, fi, si, "references", "inferred");
                        n += 1;
                    }
                }
            }
        }
        g
    }

    pub fn find(&self, q: &str) -> Option<usize> {
        self.nodes
            .iter()
            .position(|n| n.kind == "file" && n.file == q)
            .or_else(|| {
                self.nodes
                    .iter()
                    .position(|n| n.kind == "file" && n.file.ends_with(q))
            })
            .or_else(|| {
                self.nodes
                    .iter()
                    .position(|n| n.kind == "symbol" && n.label == q)
            })
    }

    fn degree(&self) -> Vec<usize> {
        let mut d = vec![0; self.nodes.len()];
        for e in &self.edges {
            d[e.from] += 1;
            d[e.to] += 1;
        }
        d
    }

    pub fn summary(&self) -> Value {
        let deg = self.degree();
        let mut files: Vec<usize> = (0..self.nodes.len())
            .filter(|i| self.nodes[*i].kind == "file")
            .collect();
        let file_edges = |i: usize| {
            self.edges
                .iter()
                .filter(|e| e.kind == "imports" && (e.from == i || e.to == i))
                .count()
        };
        files.sort_by_key(|i| std::cmp::Reverse(file_edges(*i)));
        let mut syms: Vec<usize> = (0..self.nodes.len())
            .filter(|i| self.nodes[*i].kind == "symbol")
            .collect();
        syms.sort_by_key(|i| std::cmp::Reverse(deg[*i]));
        let mut by_kind: BTreeMap<&str, usize> = BTreeMap::new();
        let mut by_conf: BTreeMap<&str, usize> = BTreeMap::new();
        for e in &self.edges {
            *by_kind.entry(e.kind).or_default() += 1;
            *by_conf.entry(e.confidence).or_default() += 1;
        }
        json!({
            "files": self.nodes.iter().filter(|n| n.kind == "file").count(),
            "symbols": self.nodes.iter().filter(|n| n.kind == "symbol").count(),
            "edges": self.edges.len(), "edges_by_kind": by_kind, "edges_by_confidence": by_conf,
            "hub_files": files.iter().take(10).map(|i| json!({"file":self.nodes[*i].file,"import_links":file_edges(*i)})).collect::<Vec<_>>(),
            "most_connected_symbols": syms.iter().take(10).map(|i| json!({"symbol":self.nodes[*i].label,"at":format!("{}:{}",self.nodes[*i].file,self.nodes[*i].line),"links":deg[*i]})).collect::<Vec<_>>(),
            "truncated": self.truncated,
            "limitations": ["definitions come from line patterns, not a full parser", "references and some imports are matched by name and may be wrong"],
        })
    }

    pub fn query(&self, symbol: &str) -> Value {
        let exact: Vec<usize> = (0..self.nodes.len())
            .filter(|i| self.nodes[*i].kind == "symbol" && self.nodes[*i].label == symbol)
            .collect();
        let hits = if exact.is_empty() {
            let q = symbol.to_lowercase();
            (0..self.nodes.len())
                .filter(|i| {
                    self.nodes[*i].kind == "symbol"
                        && self.nodes[*i].label.to_lowercase().contains(&q)
                })
                .take(20)
                .collect()
        } else {
            exact
        };
        let results: Vec<Value> = hits
            .iter()
            .map(|&i| {
                let refs: Vec<&str> = self.edges.iter().filter(|e| e.to == i && e.kind == "references").map(|e| self.nodes[e.from].file.as_str()).collect();
                json!({"symbol":self.nodes[i].label,"defined_at":format!("{}:{}",self.nodes[i].file,self.nodes[i].line),"referenced_by":refs,"confidence_of_references":"inferred"})
            })
            .collect();
        json!({"query":symbol,"matches":results})
    }

    pub fn deps(&self, file: &str) -> Result<Value> {
        let i = self
            .find(file)
            .ok_or_else(|| anyhow!("no such file in graph: {file}"))?;
        let list = |out: bool| -> Vec<Value> {
            self.edges
                .iter()
                .filter(|e| e.kind == "imports" && if out { e.from == i } else { e.to == i })
                .map(|e| json!({"file":self.nodes[if out { e.to } else { e.from }].file,"confidence":e.confidence}))
                .collect()
        };
        Ok(json!({"file":self.nodes[i].file,"imports":list(true),"imported_by":list(false)}))
    }

    pub fn path(&self, from: &str, to: &str) -> Result<Value> {
        let a = self
            .find(from)
            .ok_or_else(|| anyhow!("not found: {from}"))?;
        let b = self.find(to).ok_or_else(|| anyhow!("not found: {to}"))?;
        let mut adj: Vec<Vec<(usize, usize)>> = vec![vec![]; self.nodes.len()];
        for (k, e) in self.edges.iter().enumerate() {
            adj[e.from].push((e.to, k));
            adj[e.to].push((e.from, k));
        }
        let mut prev: HashMap<usize, (usize, usize)> = HashMap::new();
        let mut q = VecDeque::from([a]);
        let mut seen = HashSet::from([a]);
        while let Some(n) = q.pop_front() {
            if n == b {
                break;
            }
            for &(m, k) in &adj[n] {
                if seen.insert(m) {
                    prev.insert(m, (n, k));
                    q.push_back(m);
                }
            }
        }
        if a != b && !prev.contains_key(&b) {
            return Ok(json!({"connected":false,"from":from,"to":to}));
        }
        let (mut steps, mut cur) = (vec![], b);
        while cur != a {
            let (p, k) = prev[&cur];
            let e = &self.edges[k];
            steps.push(json!({"from":self.label(p),"to":self.label(cur),"edge":e.kind,"confidence":e.confidence}));
            cur = p;
        }
        steps.reverse();
        Ok(json!({"connected":true,"hops":steps.len(),"steps":steps}))
    }

    fn label(&self, i: usize) -> String {
        let n = &self.nodes[i];
        if n.kind == "file" {
            n.file.clone()
        } else {
            format!("{}@{}", n.label, n.file)
        }
    }

    pub fn dot(&self, limit: usize) -> String {
        let mut s =
            String::from("digraph rsch {\n  rankdir=LR;\n  node [shape=box, fontsize=10];\n");
        for e in self
            .edges
            .iter()
            .filter(|e| e.kind == "imports")
            .take(limit)
        {
            let style = if e.confidence == "inferred" {
                " [style=dashed]"
            } else {
                ""
            };
            s.push_str(&format!(
                "  \"{}\" -> \"{}\"{};\n",
                self.nodes[e.from].file, self.nodes[e.to].file, style
            ));
        }
        s.push_str("}\n");
        s
    }
}

pub struct GraphTool;

#[async_trait]
impl Tool for GraphTool {
    fn spec(&self) -> ToolSpec {
        ToolSpec {
            name: "graph".into(),
            description: "Code knowledge graph of the workspace (Rust, Go, Python, JS/TS, Java/Kotlin). Actions: summary (hubs, most-connected symbols), query (where a symbol is defined and which files reference it), deps (imports and importers of a file), path (shortest connection between two files or symbols), dot (Graphviz import graph). Edges are marked extracted or inferred.".into(),
            parameters: json!({"type":"object","properties":{
                "action":{"type":"string","enum":["summary","query","deps","path","dot"]},
                "symbol":{"type":"string"},"file":{"type":"string"},
                "from":{"type":"string"},"to":{"type":"string"},"limit":{"type":"integer"}
            },"required":["action"]}),
            plugin: Some("graphify".into()),
            risk: Risk::Read,
        }
    }

    async fn run(&self, ctx: &ToolContext, args: Value) -> Result<String> {
        let root = ctx.root.clone();
        let g = tokio::task::spawn_blocking(move || Graph::build(&root)).await?;
        let out = match arg_str(&args, "action")? {
            "summary" => g.summary(),
            "query" => g.query(arg_str(&args, "symbol")?),
            "deps" => g.deps(arg_str(&args, "file")?)?,
            "path" => g.path(arg_str(&args, "from")?, arg_str(&args, "to")?)?,
            "dot" => {
                return Ok(g.dot(args.get("limit").and_then(Value::as_u64).unwrap_or(300) as usize))
            }
            other => bail!("unknown action '{other}'"),
        };
        Ok(serde_json::to_string_pretty(&out)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample() -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(d.path().join("src")).unwrap();
        std::fs::write(
            d.path().join("src/main.rs"),
            "mod util;\nuse crate::util::helper_fn;\nfn main() { helper_fn(); }\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("src/util.rs"),
            "pub fn helper_fn() {}\npub struct Config;\n",
        )
        .unwrap();
        std::fs::write(
            d.path().join("app.py"),
            "from util import thing\ndef run_app():\n    pass\n",
        )
        .unwrap();
        std::fs::write(d.path().join("util.py"), "def thing():\n    pass\n").unwrap();
        d
    }

    #[test]
    fn builds_defines_imports_references() {
        let d = sample();
        let g = Graph::build(d.path());
        let q = g.query("helper_fn");
        assert_eq!(q["matches"][0]["defined_at"], "src/util.rs:1");
        assert_eq!(q["matches"][0]["referenced_by"][0], "src/main.rs");
        let deps = g.deps("src/main.rs").unwrap();
        assert_eq!(deps["imports"][0]["file"], "src/util.rs");
        let py = g.deps("app.py").unwrap();
        assert_eq!(py["imports"][0]["file"], "util.py");
    }

    #[test]
    fn path_and_dot() {
        let d = sample();
        let g = Graph::build(d.path());
        let p = g.path("src/main.rs", "Config").unwrap();
        assert_eq!(p["connected"], true);
        let none = g.path("app.py", "src/util.rs").unwrap();
        assert_eq!(none["connected"], false);
        assert!(g.dot(10).contains("\"src/main.rs\" -> \"src/util.rs\""));
    }

    #[test]
    fn missing_file_is_an_error() {
        let d = sample();
        assert!(Graph::build(d.path()).deps("nope.rs").is_err());
    }
}
