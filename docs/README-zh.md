# W1MER

[![License: MITNC-1.0](https://img.shields.io/badge/License-MITNC--1.0-red.svg)](https://github.com/pjh456/W1MER/blob/main/LICENSE)

*Only one Writer, Many Explorers Read*

[English](../README.md) | **中文**

**W1MER** 是一套面向共享代码库上长程自主运行的 Agent 团队的编排范式。

命名取自经典的 SWMR（Single Writer / Multiple Readers，单写多读）并发模型，以两条硬约束限制多 Agent 并行场景：

- **同一时刻只有一个写入者。** 唯一的一个实现者独占编译与提交（编译互斥）。任意两个 Agent 不会并发构建或写码。
- **多个读者并行。** 探索者与验证者只读，并行放批执行——调查与审查从不等待编译器。

## 安装

```sh
curl -fsSL https://raw.githubusercontent.com/pjh456/W1MER/main/install.sh | sh
w1mer install --host all   # 复制内嵌的 Agent 定义并把 CLI 放进 PATH
```

CLI 是单个 Rust 二进制，模板与各宿主 Agent 定义都编译在里面，不依赖 Python
和 skill 目录。`w1mer install` 会把 agent 定义复制到各宿主目录（opencode →
`~/.config/opencode/agents/`，claude-code → `~/.claude/agents/`，codex →
`~/.codex/agents/`）并把二进制放进 PATH；`--list` 只显示目标位置。Windows
用户下载 Release 的 zip，把 `w1mer.exe` 放进 PATH 即可。

常用命令：

```sh
w1mer init                      # 初始化 .w1mer/
w1mer next                      # 给出下一批的 reviewer / implementer / explorer
w1mer batch-start 05            # 记录批次边界、校验角色完整性、拒绝脏工作树
w1mer show 05 --files           # 已提交改动摘要（默认隐藏 lockfile 等噪音）
w1mer roadmap export            # 从 .w1mer/tasks/ 任务树重新生成 ROADMAP.md
w1mer lint                      # 按角色模板检查任务侧文档
w1mer doctor                    # 档案 / 安装 / 路线图健康检查
w1mer archive                   # 把已关闭任务树搬进 tasks_archive/
w1mer require --min 0.5.3       # 拦住过期二进制
```

skill 文本本身仍要装进宿主的 skill 目录——例如
`npx skills add pjh456/w1mer -a opencode -g`，或把 `w1mer/` 复制到
`~/.agents/skills/w1mer/`。CLI 与 skill 一起发版：会话开始时跑
`w1mer require --min 0.5.3`（本 skill 对应的版本）。

完整命令面与可选 schema 键（`gates`、`show_exclude`、`frozen_sections`、
`min_cli`）见 [`cli/README.md`](../cli/README.md)。原
`w1mer/scripts/w1mer.py` 已冻结为历史参考与黑盒对拍工具，不再跟进新命令；
正式 CLI 是 Rust 二进制。

## 为什么我自己造轮子？

市面上已有的大多数多 Agent 框架（GSD、orchestrator-workers、……）都保持着“并行数至上”的理念，允许多个拥有写权限的 Agent 并发执行。

然而，在我用它们去跑 Rust 项目的时候，这套理念成了累赘——多个 Agent 相互抢占编译和测试，CPU 占用率居高不下，甚至还给我电脑搞关机了几次！一番折腾下来，东西没做多少，Token 浪费不少！

不难发现，在编译型语言（Rust、C++ 等）的项目中，想要同时保持开发高效、Token 节约、执行顺畅这三者绝非易事，当然，这也不是“不可能三角”！

我根据我开发大型 Rust 项目的经验，总结出了一套完整的编译型多 Agent 开发框架，在保持编译单一持有的同时，并发去做只读操作，尽可能高效地利用了空等待的时间，让 Agent **长程自主进行编译型项目的高效开发** 成为了可能！

## 核心机制

### 三并发流水线调度

项目的开发被分为多个 **主批次** 和 **次批次**，每个批次以实现一个任务为中心。

通常情况下，Agent 在 **主批次** 下运行，进行三并发调度。

每个 **主批次** 并行运行三个 Agent，各处理不同的职责：

```
Reviewer（验证者）：回审上一批完成的任务（只读，写审查结果）
Implementer（实现者）：完成当前任务（唯一写入者；编译并提交）
Explorer（探索者）：调查下一任务（只读，写方案）
```

> 文雅一点地说，就是一个批次内同时包含“过去”、“现在”和“未来” XD

### 审查独立性与修复闭环

在 **主批次** 遇到异常情况时，开发进入 **次批次**，单独派一个 Fixer（修复者）：

1. Reviewer 发现问题时，Fixer 修复 Reviewer 发现的问题并补充审查文档；
2. Implementer 异常中断时，Fixer 实现 Implementer 做了一半的功能并汇报。

修复完成后，回归 **主批次**，此时的 Reviewer 就是审查 Fixer 的修复结果了。

> 根据问题的复杂度不同，有可能出现 **次批次** 套 **次批次** 的情况（Fixer 修错时）

### 中断恢复

异常退出 / 空回报的 Agent 视为*阶段未完成*，按不同的角色进行恢复：

1. Explorer/Reviewer：重新启动
2. Implementer：先看工作区
    - 干净（没有做一半的工作）：重新启动 Implementer 重做该任务
    - 脏（存在做一半的工作）：派一个 Fixer Agent 去补完做一半的工作，同时承担 Implementer 的汇报职责
3. Fixer：派一个 Fixer 继续修复

### 长期压缩上下文环境下的人格保持

实际使用中，AI 会在多次压缩上下文后逐渐丢失角色，最终导致循环崩溃，因此需要有一个程序化流程来对其进行约束。

在使用 CLI 工具时，AI 会被重新提示要求手动开启对应批次，并核对未开启 Agent 名单，在批次结束后也需要手动关闭。

这一过程有效提高了主 Agent 在长线开发中的人格保持度，经测试，角色保持从约连续 7 次压缩循环提升至如今的 **理论上无限次**。

### 能在无人值守下存活的权限模型

子 Agent 无法回答权限询问：一条 `ask` 规则就会让批次静默卡死。因此随包提供的 host 定义只使用 `allow`/`deny`：

- **读角色**（explorer / reviewer / mapper）：shell 放宽，但禁止一切编译、测试、格式化与 git 写命令；编辑权限只开放 `.w1mer/**`（禁止 `STATE.json` 与 `.git/`）。
- **写角色**（implementer / fixer）：允许编译与提交，但禁止 `git push`、改写历史、`rm -rf`、`sudo`、`cargo publish/clean/install`，以及直接改状态文件。
- **禁止嵌套团队**：每个子 Agent 都禁止再派生子 Agent，否则会破坏单写者的编译独占。

权限匹配的是原始命令文本，属于护栏而非沙箱；真正的约束仍来自提示词契约与审查。

### 滚动层级编号

任务使用无上限的滚动数字编号（`05`、`05.1`、`05.1.1`、……）。任意节点可按需追加。

例如：验证者发现后续问题就追加 `05.1`、`05.1.1`，保持编号的交叉引用稳定。

排序为前序遍历（父在前子紧跟）。

### 任务树与任务旁的文档

*与其让 AI 读不断追加的单一文档，不如以任务树作为事实源，让每个任务携带自己的方案、审查与结果文档。*

从 0.5.0 起，`.w1mer/tasks/` 是任务事实源：每个任务一个目录，每一层都放一个 `task.toml`（`05.1` 位于 `tasks/05/1/task.toml`）。`ROADMAP.md` 与 `ROADMAP_ARCHIVE.md` 是只读导出视图，由 `w1mer roadmap export` 重新生成；它们的表格格式只由一次性的 `w1mer roadmap migrate` 解析。任务侧文档（`plan.md`、`review.md`、`results.md`）与 `task.toml` 放在同一任务目录内，用 `w1mer new plan|review|results --parent <task>` 创建骨架，并由 `w1mer lint` 按角色模板检查。 <!-- docs-drift: historical-version -->

旧的系列目录已经退役：`w1mer relocate --plan` 与 `--apply` 把它们搬进任务树（领域日志与无归属文档落到 `.w1mer/docs/`），`w1mer retitle` 则把旧文档迁移到纯编号文件名加六字段 frontmatter 的契约。同一套档案还通过 `w1mer mcp` 标准输入输出服务器暴露为七个工具，因此 Agent 通过 CLI 或 MCP 操作，而不是手改生成文件。

任务本身被划分为 `todo`, `done`, `reviewed`, `issue` 四类：

- `todo`: 尚未实现的待做项
- `done`: 已完成但未经审查的项
- `reviewed`: 经审查无误后可以保持不变的项
- `issue`: 经审查发现问题，等待 Fixer 在再次实现的项

### 账单友好的分层 codebase 文档

在项目的持续迭代过程中，传统的“一次 codebase，到处使用”反而会增加噪音。

我认为，codebase 应该是保持整体长期不变，细节持续更新的，这样才能帮助 Agent 更好理解当前进度，而不是回头去看过时的文档，反而还需要补充更多的源码。

W1MER 的 codebase 文档分三层：

- **定位快路径**：可选的、由脚本生成的 `ARCH_MAP.md` / `ORIENT.md`（简短的定位图），包含模块表、依赖边、入口链路与“改哪里”。Agent 先读它，常规任务不必支付整套文档的代价；
- **稳定层**：长期存活的项目地图，设计较少变化，且根据模块进行文档拆分，避免更新时需要跨文档更新，也降低了重建时的输入与输出成本和模型上下文要求；overview 文档（`STACK → STRUCTURE → CONVENTIONS`）保持固定顺序，但**按需读取**——只在任务涉及工具链、构建或依赖方向时读；
- **动态层**：与稳定层完全隔离，形成一套系列文档体系，也可以用 CLI 工具快速查询。

所有角色还遵守**上下文纪律**：先用搜索/索引定位定义与调用方，再按需读取相关上下文；不整份通读模块文档、测试语料、生成文件、锁文件或基准数据，读取量与任务规模相称。

每个 **主批次** 中，Reviewer 还承担着观察架构变化的职责，用
`w1mer delta -m <模块> "..."` 追加一行架构影响摘要；定期用
`w1mer sync --apply` 把增量合并进模块文档。

架构文档的更新定期进行，把增量合并进稳定文档并清空变更日志。

## 项目布局

```
W1MER/
├── README.md           # 本文件（英文版）
├── install.sh          # 一行安装脚本（下载 Release + SHA256 校验）
├── cli/                # Rust CLI（单 crate，含测试与 release 配置）
│   ├── src/            #   命令、schema、状态账本、路线图、内嵌资源
│   └── tests/          #   端到端 CLI 测试
├── docs/
│   └── README-zh.md    # 中文版 README
├── .github/workflows/  # CLI 检查 + 跨平台 Release
└── w1mer/              # skill 包（宿主 Agent + 文档 + 模板）
    ├── SKILL.md        #   skill 入口（Anthropic Agent Skills 格式）
    ├── roles/          #   角色提示词唯一源（single source of truth）
    ├── references/     #   角色 / 调度 / 归档 / codebase / 映射规范
    ├── templates/      #   .w1mer/ 脚手架 + schema.yaml 注册表（编译进二进制）
    ├── scripts/        #   w1mer.py 参考实现 + gen_hosts.py 生成器
    ├── tests/          #   黑盒套件（同时作为 Rust 对拍套件）
    └── hosts/          #   生成的宿主 agent 定义（编译进二进制）
        ├── agents.json #     角色元数据 + OpenCode 权限块
        ├── opencode/   #     .md agent → ~/.config/opencode/agents/
        ├── claude-code/ #    .md agent → ~/.claude/agents/
        └── codex/      #     .toml agent → ~/.codex/agents/
```

## 开发

```sh
cd cli
cargo fmt --all -- --check
cargo clippy --all-targets -- -D warnings
cargo test                       # 单元 + 端到端
cargo build --release
```

原 Python 套件仍可作为 Rust 二进制的黑盒对拍：

```sh
cd w1mer && W1MER_CLI=../cli/target/release/w1mer python3 -m unittest discover -s tests -v
```

发布由推送 `v*` 标签触发；工作流会校验标签与 `cli/Cargo.toml` 版本一致，
产出 Linux（gnu + musl）、macOS、Windows 包并附 SHA256。

## 状态

已经投入实际应用环境，并在下列项目中参与长期开发维护：

- [OxideJS](https://github.com/pjh456/OxideJS/): 基于 Rust 的 JavaScript 执行引擎
- [pjh_cli](https://github.com/pjh456/pjh_cli/): 基于 C++20 的跨平台 CLI 工具集

## 环境坑

Agent 的工具 shell 通常是**非交互、非登录 bash**：不会读 `~/.bashrc` 或 `~/.profile`。如果终端里 `cargo`/`rustc` 正常而 Agent 里找不到，把 rustup 的 shim 暴露到系统 PATH（shim 会自行解析当前工具链，行为无损）：

```sh
for f in ~/.cargo/bin/*; do sudo ln -s "$f" /usr/local/bin/; done
```

用 `bash -c 'cargo --version && cargo nextest --version'` 验证，而不是交互式 shell。

同样，harness 提供的临时目录可能归 root 所有（`drwxr-xr-x root root /tmp/opencode`）。要么 `chown` 给当前用户，要么统一改用用户可写的目录；不要让 Agent、提示词与任务书各说各话。

## 常见问题

### W1MER 是否会影响其他 Skill 使用？

W1MER 只约束了项目的开发规范，不会对知识类 Skill 造成影响。但不建议与 Oh-My-Opencode 等自定义编排流程的 Skill 结合使用，该操作属于未经测试与兜底的未定义行为。
