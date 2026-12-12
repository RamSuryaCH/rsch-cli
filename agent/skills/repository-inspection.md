---
name: rsch-repository-inspection
description: Inspect a repository with RSCH's read-only graph, search and inspection commands.
---

# Repository inspection

Start with capability and workspace state:

```sh
rsch doctor
rsch tools
```

Use the smallest read-only query that answers the question:

```sh
rsch graph summary                 # hub files and most-connected symbols
rsch graph query <symbol>          # where it is defined, and which files reference it
rsch graph deps <file>             # what a file imports, and what imports it
rsch graph path <from> <to>        # shortest connection between two files or symbols
rsch graph dot > deps.dot          # Graphviz import graph
rsch run grep '{"pattern":"TODO|FIXME"}'
rsch run loc
rsch run project_info
rsch rea inspect ./binary          # format, architecture, entry point, libraries, SHA-256
rsch rea strings ./binary          # printable strings and URLs
```

The code graph covers Rust, Go, Python, JavaScript and TypeScript, and Java and Kotlin. Definitions come from
line patterns, not a full parser, and references and some imports are matched by name. Edges are marked
`extracted` or `inferred`, so say which one you relied on.

Results are evidence, not proof of completeness. Tools describe this checkout, and reverse-engineering results
are static analysis only: the target is never run.
