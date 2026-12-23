# Development

The workspace is configured to fetch crates.io dependencies through the `rsproxy.cn` sparse mirror:

```toml
[source.crates-io]
replace-with = "rsproxy"

[source.rsproxy]
registry = "sparse+https://rsproxy.cn/index/"
```

This source replacement changes the download endpoint. It does not rename packages or alter the canonical crates.io sources recorded in `Cargo.lock`.

Fetch dependencies once, then use the repository's offline checks:

```sh
cargo fetch --locked
sh scripts/release-check.sh
python3 -B -m unittest discover -s scripts/tests -q
sh scripts/docs-check.sh
```

The release scripts deliberately set `CARGO_NET_OFFLINE=true` after preparation. They fail when required dependencies are absent from the local cache instead of silently contacting a registry.
