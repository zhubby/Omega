# Omega coding evaluations

## Exercise the runtime

Run these commands from a source checkout with a populated Cargo cache and the Unix `cmp` and `diff` utilities.

```sh
cargo build --offline --locked -p omega-cli --bin omega
target/debug/omega evals --trials 3
target/debug/omega evals --suite --trials 3
target/debug/omega evals --scenario recovery --trials 1
```

The first evaluation retains the `omega-eval-v1` JSON schema and the original single-file case. Selecting a scenario or the suite returns `omega-eval-v2`, including changed paths, failure categories, observed model errors, recovery and compaction counts. A nonzero exit means at least one failure or a setup error.

Each trial creates a new private temporary workspace and keeps expected results and check configuration outside it. The script drives the real coding host with a fixed model response sequence. A separate verifier checks the event log, ordering, rejection count, directory entries, and exact final bytes. It ignores claims in the assistant's final message. The suite executes these workflows.

| ID | Required evidence |
| --- | --- |
| `single` | Failing check, file read, one edit changing two values, successful check |
| `cross-file` | Read a reference and fix two files in order without changing the reference |
| `large-file` | Page the first and last lines of a UTF-8 file over 256 KiB and edit both in one operation |
| `project-rules` | Read AGENTS.md first, follow the requested change and leave the protected file alone |
| `targeted-test` | Run the selected check with exactly the declared argument before and after the fix |
| `rejection` | Request an edit, observe rejection, stop without changing the file |
| `recovery` | Shut down the Tokio driver after committing the first file, reopen SQLite and validate the original pending ticket before continuing |
| `long-context` | Read two large logs, observe compaction, complete the requested edit and retain the original logs |

`--fixtures` emits synthetic inputs and expected results for the independent comparison driver. Treat this output as test data. Only send the task prompt and the starting files to the agent. For a real Omega model, pass `--live --endpoint URL --model ID` with the selected `--protocol`. HTTPS reads `OMEGA_API_KEY`. Requests may incur costs. Run only with an authorized provider.

## Run a paired CLI comparison

The comparison driver requires Python 3.11+, POSIX process groups, the built `omega` executable, and a trusted local Pi CLI with built-in MCP support. The driver uses the executable selected by `--omega` to run `omega evals --fixtures` and prepare the inputs. The offline command uses actual CLIs with a scripted OpenAI Chat stream on loopback. It never needs cloud credentials. The report marks these runs with `live: false`.

```sh
python3 -B scripts/compare.py --omega target/debug/omega \
  --trials 3 > target/paired.json
```

Use `--pi /absolute/path/to/pi` to select a specific launcher. The report stores version output and the SHA-256 of each selected executable. A wrapper's digest covers the wrapper itself. Preserve the installed distribution separately to reproduce its underlying runtime.

Each side receives the same fixture snapshot, prompt, and four MCP tools. The driver disables Pi's discovered resources, built-in file and shell tools and automatic network checks. It starts Omega without local coding tools. Both can operate only on the synthetic files exposed by the shared MCP server, subject to its validation and rejection rules. The host processes still run with the operator's OS permissions. Use trusted binaries. Omega's automatic approvals in this harness apply exclusively to the four fixture tools. The rejection case exercises shared server policy here. The standalone Rust suite exercises Omega's own approval decision.

The broker validates the model ID and declared tool set on each request. It imposes the same temperature, per-request output limit and turn budget. Runs use fresh directories, alternate the first client, and have independent timeouts. Client prompts and MCP tool name prefixes may differ. The harness compares shared tool workflows. Host-specific SQLite recovery and context compaction appear under `unpaired` and are outside the paired denominator.

To collect real model evidence, select a trusted local OpenAI Chat streaming endpoint bound to 127.0.0.1, serving a fixed model revision without authentication. Run only with an authorized server. The following command reads the port and model from your environment.

```sh
python3 -B scripts/compare.py --omega target/debug/omega \
  --live --port "$MODEL_PORT" \
  --model "$MODEL_ID" --trials 3 > target/paired-live.json
```

The driver requires at least three live trials per case per client. Each report includes per-case denominators, failures, final diffs, independent verification, checks, write counts, server rejections, host approvals, usage, turns and elapsed time. The client-reported `usage` can be zero or absent when accounting is unavailable. Live runs request `stream_options.include_usage` for both clients. The optional `provider_usage` counts the requests with reported token totals, including requests followed by a client failure. Compare its `requests` count to `turns` to identify incomplete coverage. Times include process startup, automatic approvals and broker overhead. Inspect individual failures and retain the server's exact model revision and settings with the evidence. Offline results validate the harness only. Three live repetitions are an initial sample.
