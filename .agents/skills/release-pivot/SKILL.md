---
name: release-pivot
description: Execute the standard Pivot release workflow on main — pre-flight git/GitHub checks, workspace quality gates (tests & clippy), version bump and annotated tag via scripts/release.sh, and exact tag/SHA verification of .github/workflows/release.yml and GitHub Release assets (Pivot.dmg, latest.json). Use for requests such as "发版", "发布新版本", "打 release tag", "走 pivot 发布流程", "release pivot", or "cut a new pivot release".
---

# Release Pivot

在 `pivot` 仓库 `main` 分支执行标准发版：预检仓库与远端状态、运行本地质量门禁、通过 `scripts/release.sh` 递增版本并打附注 tag，最后按精确 tag 与 commit SHA 跟踪 `.github/workflows/release.yml` 并校验 GitHub Release 产物（`Pivot.dmg`、`latest.json`）。

## 发版不变量（Release Invariants）

- **单仓单分支**：仅在 `pivot` 仓库根目录（以 `git rev-parse --show-toplevel` 与 `gh repo view` 确认为 `vsnote/pivot`，不硬编码绝对路径）的本地 `main` 分支操作。
- **工作区与暂存区洁净**：进入发版流程前工作区与暂存区必须完全干净。`scripts/release.sh` 会直接运行 `git commit`，任何无关已暂存改动都会被误打进发版提交。若存在未提交改动，必须先由用户确认并明确分离或单独提交；绝不使用 `git add .`、`git add -A`、`--force`、自动 `stash` 或 `rebase`。
- **Fast-forward 与不可变 Tag**：先拉取远端 `main` 与全部 tags，确认本地 `main` 与 `origin/main` 对齐（仅允许 fast-forward，禁止落后或分叉）；确认 `gh auth status` 有效且目标 tag 在本地和远端均不存在；绝不覆盖、删除重打或强推已有 tag。
- **门禁先行**：必须先在本地通过完整测试与 clippy 门禁，再执行版本号修改、提交或打 tag。
- **精确匹配 CI Run**：跟踪 GitHub Actions 时，必须同时匹配 workflow 文件 `release.yml`、`push` 事件、`headBranch == "$TAG_NAME"` 与完整 40 位 `headSha == "$RELEASE_SHA"`，绝不盲取“最新一条 run”。

## 1. 预检环境、同步状态与确定目标版本

1. 确认仓库根目录、当前分支、工作区洁净度及 GitHub 认证与仓库身份：

   ```bash
   git rev-parse --show-toplevel
   git branch --show-current
   git status --short --branch
   gh auth status
   gh repo view --json nameWithOwner --jq .nameWithOwner
   gh workflow list --all
   ```

   要求：分支为 `main`，`git status --short` 无任何输出，仓库为 `vsnote/pivot`，且 `Release macOS App` 工作流处于 `active`。

2. 刷新远端 `main` 与 tags，检查分支对齐与待发布变更范围：

   ```bash
   git fetch origin main --tags --prune
   git rev-list --left-right --count origin/main...main
   latest_tag="$(git tag --list 'v*' --sort=-v:refname | head -n 1)"
   echo "latest_tag=${latest_tag}"
   git log --oneline "${latest_tag}..HEAD"
   ```

   - `origin/main...main` 左侧计数（behind）必须为 `0`；若落后或分叉，立即停止，不自动修复历史。
   - 若右侧计数（ahead）> `0`，先列出 `git log --oneline origin/main..main` 并向用户确认所有未推送提交均属于本次发版范围，同时验证 `git merge-base --is-ancestor origin/main HEAD`。
   - 若 `${latest_tag}..HEAD` 为空（自上次发版后无新提交），向用户确认是否确实需要空发版，默认停止。

3. 校验两处 crate 当前版本号一致（`scripts/release.sh` 仅从 `crates/pivot-desktop/Cargo.toml` 读取旧版本，但 CI `build-macos` 会严格校验两者一致）：

   ```bash
   core_ver="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/pivot-core/Cargo.toml | head -n 1)"
   desktop_ver="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/pivot-desktop/Cargo.toml | head -n 1)"
   echo "core=${core_ver} desktop=${desktop_ver}"
   test -n "${core_ver}" && test "${core_ver}" = "${desktop_ver}"
   ```

4. 确定版本递增参数 `<bump>`（`scripts/release.sh` 支持 `patch`、`minor`、`major` 或显式 `x.y.z` / `vx.y.z`，缺省为 `patch`）：

   - **`patch`（默认）**：缺陷修复、UI 精简与体验打磨、常规增量功能或服务商/协议兼容适配（`0.3.x` 日常发版默认选择）。
   - **`minor`**：成组核心新特性、较显著的架构/交互升级或阶段性里程碑版本。
   - **`major`**：不兼容的重大架构或协议变更、正式大版本里程碑。
   - **显式 `x.y.z`**：用户明确指定目标版本号时使用。

   若用户未指定递增类型且变更规模存在歧义（例如包含较大特性但不确定选 `patch` 还是 `minor`），先询问确认。随后核验目标 `TAG_NAME="v<NEW_VER>"` 在本地与远端均不存在：

   ```bash
   test -z "$(git tag --list "${TAG_NAME}")"
   test -z "$(git ls-remote --tags origin "refs/tags/${TAG_NAME}")"
   ```

## 2. 运行质量门禁

在修改任何版本号前，完整执行仓库质量门禁（与 `README.md` 及 `.github/workflows/release.yml` 保持一致）：

```bash
cargo test --workspace
cargo clippy -p pivot-desktop --all-targets -- -D warnings
```

- 若本次变更涉及 `crates/pivot-core`，建议同步确认 `cargo clippy --workspace --all-targets -- -D warnings`。
- 若本次变更涉及 `scripts/bundle_macos.sh`、应用图标或打包元数据，可在发版前额外执行本地打包冒烟检查：

  ```bash
  cargo build --release -p pivot-desktop
  bash scripts/bundle_macos.sh
  ```

- 任一检查失败立即停止，绝不跳过门禁继续发版。

## 3. 预览并执行版本递增与打 Tag

1. 先用 `--dry-run` 预览版本计算结果（不修改任何文件）：

   ```bash
   bash scripts/release.sh --dry-run <bump>
   ```

   核对输出的 `Preparing release: <OLD> -> <NEW> (v<NEW>)` 符合预期，且与上一步校验的 `${TAG_NAME}` 一致。

2. 执行发版脚本：

   - **标准发布（更新版本、校验编译、提交、打附注 tag 并推送 `HEAD` 与 tag）**：

     ```bash
     bash scripts/release.sh <bump>
     ```

     脚本将依次更新 `crates/pivot-core/Cargo.toml` 与 `crates/pivot-desktop/Cargo.toml`，运行 `cargo check --workspace --quiet` 刷新 `Cargo.lock`，仅暂存这 3 个文件并创建提交 `chore(release): v<NEW>` 与附注标签 `git tag -a "v<NEW>" -m "Release v<NEW>"`，随后推送 `HEAD` 与 `v<NEW>` 到 `origin`。

   - **本地预检模式（`--no-push`）**：需要先人工审阅发版 commit 与 tag 内容再推送时使用：

     ```bash
     bash scripts/release.sh --no-push <bump>
     git show --stat HEAD
     git show "${TAG_NAME}" --no-patch
     ```

     确认仅变更 `crates/pivot-core/Cargo.toml`、`crates/pivot-desktop/Cargo.toml`、`Cargo.lock` 后，手动 fast-forward 推送：

     ```bash
     git push origin main:main
     git push origin "refs/tags/${TAG_NAME}"
     ```

3. 校验版本一致性并锁定本次发版的精确 SHA 与远端引用：

   ```bash
   CORE_VER="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/pivot-core/Cargo.toml | head -n 1)"
   DESKTOP_VER="$(sed -n 's/^version = "\(.*\)"/\1/p' crates/pivot-desktop/Cargo.toml | head -n 1)"
   TAG_NAME="v${DESKTOP_VER}"
   test "${CORE_VER}" = "${DESKTOP_VER}"
   RELEASE_SHA="$(git rev-parse "${TAG_NAME}^{commit}")"
   test "${RELEASE_SHA}" = "$(git rev-parse HEAD)"
   git ls-remote --heads origin main
   git ls-remote --tags origin "refs/tags/${TAG_NAME}" "refs/tags/${TAG_NAME}^{}"
   ```

   确认远端 `refs/heads/main` 与 `refs/tags/${TAG_NAME}^{}` 均严格等于 `${RELEASE_SHA}`。

## 4. 精确跟踪 GitHub Actions 与验证 Release 产物

推送 `v*` tag 会触发 `.github/workflows/release.yml`（`Release macOS App`），按序运行 3 个 job：

1. `create-release`（`Prepare Release`，`ubuntu-latest`）：生成中文分类 Changelog 并创建 Draft Release `Pivot v<NEW>`；
2. `build-macos`（`Build macOS Universal App`，`macos-latest`）：校验双 crate 版本与 tag 一致、运行 `cargo test --workspace`、分别编译 `aarch64-apple-darwin` 与 `x86_64-apple-darwin`、执行 `bash scripts/bundle_macos.sh universal "<NEW>"` 生成并上传 `target/bundle/Pivot.dmg`；
3. `publish-release`（`Publish Release`，`ubuntu-latest`）：生成上传自动更新清单 `latest.json`（含 `darwin-aarch64` / `darwin-x86_64` 的 `Pivot.dmg` 链接，供 `crates/pivot-desktop/src/updater.rs` 使用），并将 Release 正式公开（`draft: false`）。

执行验证：

1. 轮询查找精确匹配 `release.yml`、`push` 事件、`headBranch == "${TAG_NAME}"` 且 `headSha == "${RELEASE_SHA}"` 的 workflow run（绝不盲取最新一条）：

   ```bash
   RUN_ID=""
   for _ in $(seq 1 24); do
     RUN_ID="$(
       gh run list \
         --workflow release.yml \
         --event push \
         --commit "${RELEASE_SHA}" \
         --limit 20 \
         --json databaseId,headBranch,headSha \
         --jq ".[] | select(.headBranch == \"${TAG_NAME}\" and .headSha == \"${RELEASE_SHA}\") | .databaseId" \
         | head -n 1
     )"
     [[ -n "${RUN_ID}" ]] && break
     sleep 5
   done
   test -n "${RUN_ID}"
   ```

2. 等待整条 workflow 完成并二次核验完整状态与所有 job：

   ```bash
   gh run watch "${RUN_ID}" --exit-status --interval 15
   gh run view "${RUN_ID}" --json status,conclusion,headBranch,headSha,url,jobs
   ```

   要求：`status == "completed"`、`conclusion == "success"`、`headBranch == "${TAG_NAME}"`、`headSha == "${RELEASE_SHA}"`，且 3 个 job 全部为 `success`。

3. 校验 GitHub Release 公开状态与必需产物：

   ```bash
   gh release view "${TAG_NAME}" \
     --json tagName,name,isDraft,isPrerelease,url,assets \
     --jq '{tagName, name, isDraft, isPrerelease, url, assets: [.assets[] | {name, size, state, contentType}]}'
   ```

   核验要点：
   - `tagName` 为 `${TAG_NAME}`，`name` 为 `Pivot ${TAG_NAME}`；
   - `isDraft` 为 `false`，`isPrerelease` 为 `false`；
   - `assets` 同时包含 `Pivot.dmg`（`application/x-apple-diskimage`，`state: uploaded`，体积非空）与 `latest.json`（`application/json`，`state: uploaded`）；
   - 如需核对更新清单内容，直接输出到标准输出而不写入仓库目录：`curl -fsSL "https://github.com/vsnote/pivot/releases/download/${TAG_NAME}/latest.json"`，确认 `version` 与 `Pivot.dmg` 链接均指向 `${TAG_NAME}`。

## 5. 汇报发版结果

发版完成后简明汇报：

- 本次版本号、tag（如 `v0.3.21`）、commit SHA 与提交信息（`chore(release): v0.3.21`）；
- 本地质量门禁执行结果（`cargo test --workspace`、`cargo clippy` 等）；
- GitHub Actions run URL、精确核验的 `headBranch` / `headSha` 与 3 个 job 结论；
- GitHub Release URL、`isDraft` 状态以及 `Pivot.dmg`、`latest.json` 产物校验结果（大小与上传状态）；
- 若中途任何步骤中止或失败，明确说明当前已发生的状态与阻塞点，绝不提前宣称发版成功。

## 失败与中止条件

| 异常场景 | 立即动作 | 恢复提示 |
| :--- | :--- | :--- |
| 工作区或暂存区不干净 | 立即停止，不修改版本、不执行 `scripts/release.sh` | 展示 `git status --short`，由用户先提交、清理或明确隔离无关改动；绝不 `git add .` 或自动 `stash`。 |
| 不在 `main` 分支，或与 `origin/main` 落后/分叉 | 立即停止 | 提示用户切回 `main` 并手动 `git pull --ff-only origin main` 或解决分叉；绝不自动 `rebase` 或 `--force`。 |
| `pivot-core` 与 `pivot-desktop` 版本不一致 | 立即停止 | 提示先核对两个 `Cargo.toml` 差异原因并人工对齐后再进入发版。 |
| `cargo test` 或 `cargo clippy` 失败 | 立即停止，保留完整报错 | 修复问题并重新通过质量门禁后再执行 Step 3。 |
| 目标 tag 本地或远端已存在 | 立即停止 | 核对目标版本是否已发布，改用更高版本号；绝不删除重打或强推覆盖已有远端 tag。 |
| `scripts/release.sh` 提交/打 tag 后推送失败 | 立即停止，**不要**再次运行 `scripts/release.sh`（会重复递增版本号） | 用 `git ls-remote` 核实远端状态：若仅网络抖动且远端未前进，手动补推 `git push origin main:main && git push origin "refs/tags/${TAG_NAME}"`；若远端已前进导致拒绝，交由用户决策，禁止强推。 |
| `release.yml` 未出现、超时或任意 job 失败 | 立即停止，运行 `gh run view "${RUN_ID}" --log-failed` 收集日志 | 明确告知 `main` 与 tag 已推送、Draft Release 可能已存在但未公开；未经用户单独授权，绝不私自取消/重跑 workflow、删除远端 tag 或回滚 `main`。 |
