# Development

## Build and preview the documentation

Run these commands from the repository root with Cargo and Python 3.11 or later.

```sh
cargo install mdbook --version 0.4.52 --locked
sh scripts/docs-check.sh
mdbook serve --open
```

The check builds the book in `target/book/` and verifies chapter coverage, edit links, local files and anchors offline. The preview at <http://localhost:3000> reloads when you save a change.

Edit `docs/README.md` for the home page. For a new chapter, add a Markdown file under `docs/`, link it from `docs/SUMMARY.md` and list its path in `scripts/rc-source-files.txt` for source packages. Use relative links ending in `.md` between chapters so they work on GitHub and in the book.

## Dependency mirror

The workspace is configured to fetch crates.io dependencies through the `rsproxy.cn` sparse mirror:

```toml
[source.crates-io]
replace-with = "rsproxy"

[source.rsproxy]
registry = "sparse+https://rsproxy.cn/index/"
```

This source replacement changes the download endpoint. It does not rename packages or alter the canonical crates.io sources recorded in `Cargo.lock`.

## Workspace checks

Fetch dependencies once, then run the offline checks.

```sh
cargo fetch --locked
sh scripts/release-check.sh
python3 -B -m unittest discover -s scripts/tests -q
```

The release scripts deliberately set `CARGO_NET_OFFLINE=true` after preparation. They fail when required dependencies are absent from the local cache instead of silently contacting a registry.
