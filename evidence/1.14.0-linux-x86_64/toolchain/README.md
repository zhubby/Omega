# Linux x86_64 工具链复验

本目录记录 Omega 1.14.0 在 Rust 和 Cargo 1.97.1 上的离线检查与测试。每次复验使用经过校验的同一源码包、独立的 HOME 和 Cargo 缓存，以及一个全新的构建目录。六条命令共享这次构建的中间产物。系统编译器、链接器和 Python 来自 Linux 主机。该机器未测试更早的 Rust 版本，项目仍未承诺 MSRV。

## 准备

准备 Python 3.13.16、系统构建依赖、Rust 1.97.1，以及已缓存三个锁文件所需的 rsproxy 索引和 crate 归档。工具链下载清单和各组件的 SHA-256 见本目录的 `report.json`。原始安装包来自镜像，已按 Rust 官方清单核对。复验可使用 rustup 已安装的 `1.97.1-x86_64-unknown-linux-gnu`，也可将 `compiler` 指向具有相同组件的独立安装目录。

在仓库根目录运行下列命令。若未保留验收目录，先将 `package` 改为相同摘要的源码归档路径。

```bash
set -eu
package=target/v14/acceptance/dist/packages/omega-1.14.0-source.tar.gz
printf '%s  %s\n' 5f314f2adcef4a485796b19a598ff07d7da267cc60feabe116efb0e079c8e5e2 "$package" | sha256sum -c -
compiler="$(dirname "$(rustup which --toolchain 1.97.1 rustc)")"
work="$(mktemp -d)"
mkdir -p "$work/home" "$work/tmp" "$work/cargo/registry" "$work/src"
for sub in index cache; do
  mkdir "$work/cargo/registry/$sub"
  cp -a "${CARGO_HOME:-$HOME/.cargo}/registry/$sub"/rsproxy.cn-* "$work/cargo/registry/$sub/"
done
tar -xzf "$package" -C "$work/src"
cd "$work/src/source"
env -i HOME="$work/home" TMPDIR="$work/tmp" PATH="$compiler:$(dirname "$(command -v python3)"):/usr/bin:/bin" \
  CARGO_HOME="$work/cargo" CARGO_TARGET_DIR="$work/build" CARGO_NET_OFFLINE=true \
  LANG=C.UTF-8 LC_ALL=C.UTF-8 CARGO_BUILD_JOBS=4 CARGO_INCREMENTAL=0 RUST_TEST_THREADS=3 \
  CARGO_PROFILE_DEV_DEBUG=0 CARGO_PROFILE_TEST_DEBUG=0 PYTHONDONTWRITEBYTECODE=1 bash -eu <<'CHECK'
rustc -vV
cargo -vV
python3 --version
cargo check --offline --locked --workspace --all-targets
cargo check --offline --locked --all-targets --manifest-path examples/rc_host/Cargo.toml
cargo check --offline --locked --all-targets --manifest-path examples/live_host/Cargo.toml
cargo test --offline --locked --workspace
cargo test --offline --locked --manifest-path examples/rc_host/Cargo.toml
cargo test --offline --locked --manifest-path examples/live_host/Cargo.toml
CHECK
```

`report.json` 中的原始日志摘要对应本机 `target/v14/r3-toolchain/logs/<阶段名>.log`，日志包含绝对路径与耗时，复验时应比较工具版本、源码身份、退出码和通过、忽略及失败次数。Rust 的 `ignored` 用例不计入通过数。
