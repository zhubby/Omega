# 离线扩展包

使用仓库中的 `scripts/extension_packages.py` 管理显式选定的本地目录或本地 Git 仓库。需要 Unix、Python 3.11 或更新版本。Git 来源还需可用的 Git 和已在本地的完整提交。脚本不会搜索项目资源、安装依赖、执行构建钩子或启动扩展。

扩展进程具有宿主用户的操作系统权限。把安装目录放在所有可写工作区之外，只安装审阅过的程序和文件。清单中的权限声明供审阅与锁定，不提供进程隔离。运行不可信项目时请另行隔离操作系统权限。

## 准备包

在包的根目录保存 `omega-extension.json`。以下示例使用已经构建好的可执行文件 `bin/review` 和一个额外资源文件。程序可以依据自身路径查找资源。启动进程的工作目录由宿主决定。

```json
{
  "version": "1.0.0",
  "permissions": ["read"],
  "files": ["data/rules.txt"],
  "extension": {
    "namespace": "review",
    "program": "bin/review",
    "protocol": 2,
    "tools": [],
    "allow_tools": ["read_file", "list_files"],
    "status": "read only",
    "commands": [
      {"name": "diff", "shortcut": "alt+r", "template": "Examine {{input}}"}
    ]
  }
}
```

- 包清单、程序和 `files` 中的文件会一起复制。最多声明 128 个额外文件，总量上限 64 MiB，清单上限 1 MiB。目录和文件名使用 ASCII 字母、数字、下划线、短横线及非首位点号。路径相对包根目录，禁止符号链接。
- `version` 由三个十进制整数组成。权限列表可包含 `read`、`write`、`network`、`secret`、`destructive` 和 `process`。没有权限声明时填空数组。工具筛选由宿主依据 `allow_tools` 等配置执行。
- `extension` 使用[进程扩展协议](README.md)的单个配置项。包内的 `program` 为相对路径。安装后自动转换为包含内容摘要的绝对路径。避免将凭据写入程序参数、清单或附带文件。

## 审阅和安装

在 Omega 源码根目录运行。先核查程序来源、摘要、工具定义和权限。SHA-256 覆盖清单及所有声明文件的相对路径、内容摘要和可执行位。它可用于检测内容变化，发布者身份需另外验证。

```sh
prefix="$HOME/.local/share/omega/extensions"
pkg=/srv/review-package
python3 -B scripts/extension_packages.py --prefix "$prefix" inspect "$pkg"
python3 -B scripts/extension_packages.py --prefix "$prefix" install "$pkg" --sha256 "$REVIEWED_SHA256"
python3 -B scripts/extension_packages.py --prefix "$prefix" verify
python3 -B scripts/extension_packages.py --prefix "$prefix" list
omega-tui --demo --extensions "$prefix/current/extensions.json"
```

安装前将 `REVIEWED_SHA256` 设置为审阅通过的包摘要。Git 来源在 `inspect`、`install` 或 `upgrade` 时附加相同的 `--commit FULL_COMMIT`。参数必须是提交的完整对象 ID。脚本直接读取该提交，工作树中的改动不会参与安装。省略 `--commit` 时读取工作目录。

## 升级和恢复

先结束可能有未完成操作的宿主，保留原扩展目录及数据库备份。换版本或禁用扩展会改变宿主配置和已有审批的绑定。

```sh
python3 -B scripts/extension_packages.py --prefix "$prefix" upgrade review "$pkg" --sha256 "$NEW_SHA256"
python3 -B scripts/extension_packages.py --prefix "$prefix" rollback review
python3 -B scripts/extension_packages.py --prefix "$prefix" disable review
python3 -B scripts/extension_packages.py --prefix "$prefix" enable review
python3 -B scripts/extension_packages.py --prefix "$prefix" remove review
```

升级需要相同的命名空间和更高的版本，保留原来的启用状态。回退会交换当前版本与前一版本。移除只改变当前选择，缓存仍可用于还原。关闭全部扩展后可省略宿主的 `--extensions` 参数。

每次选择变更都会在目录锁内校验已启用的程序，生成同一批次的 `current/lock.json` 与 `current/extensions.json`，最后原子切换 `current`。校验失败会保留原选择。`verify` 还会检查禁用和可回退的版本。命令运行之间请保护安装目录及其上级目录。

离线重装时保存原 `current/lock.json` 的副本、独立记录的锁文件 SHA-256 和整个 `objects` 缓存。将缓存放入同一用户管理的专用目录后运行以下命令。锁文件中的原始来源只作记录，恢复过程从缓存读取。

```sh
python3 -B scripts/extension_packages.py --prefix "$prefix" restore /srv/backup/lock.json --sha256 "$LOCK_SHA256"
python3 -B scripts/extension_packages.py --prefix "$prefix" verify
```

`restore` 会替换整组扩展选择，依据新目录生成宿主配置。脚本不会自动清理历史配置或缓存。
