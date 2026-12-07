# AI コーディングガイドライン（weaver）

AI エージェントを用いて `weaver` の Rust コードや Docker 設定を変更する際は、原本保護・クラッシュ復旧性・ビルド再現性を壊さないため以下のルールを厳守する。

## 1. 絶対不変条件（変更前に必ず確認）

1. **原本ストレージ不変**: `ORIGINAL_STORAGE_ROOT`（`/storage`）配下へは一時ファイルを含め一切書き込まない。
2. **全成果物アトミック公開**: 変換は一時ディレクトリ（`/tmp/weaver-{mediaId}`）で行い、全ファイルの変換が成功した後にのみ `DERIVED_STORAGE_ROOT`（`/derived`）へ `.writing` → `sync_all()` → `rename` で配置する。
3. **マルチテナント境界**: Live Photo の `paired_video_key` は `original_key` と同一 `familyId` かつ `live` カテゴリのキーのみ許可し、他家族の領域を参照させない。
4. **結合テスト・復旧テスト互換**: `CLAIM_NEXT_JOB_SQL` の先頭文字列 `SELECT id, kind,` は隣接リポジトリ `tsumugi/tests/recovery.sh` が監視しているため変更しない。

## 2. AI が出しやすい不具合を防ぐ Rust 実装原則

- **副作用と環境依存の分離**: Rust 2024 では `std::env::set_var` が `unsafe` であるため、環境変数読込は `Config::from_lookup` のようなクロージャ注入で単体テスト可能に保つ。
- **本番コードでのパニック禁止**: `unwrap()` / `expect()` / `panic!` / インデックス直アクセスによるパニックを避け、`anyhow::Result` と `.context(...)` で原因を追跡できるエラーを返す（`#[cfg(test)]` 内を除く）。
- **外部プロセスとシグナルの安全な制御**:
  - `ffmpeg` / `convert` は必ず `kill_on_drop(true)` とタイムアウト付きで実行し、ゾンビ・孤児プロセスを残さない。
  - `SIGTERM` / `SIGINT` 受信時は実行中ジョブのトランザクションを安全に完了させてからループを抜け、待機中は即座にクリーン終了する。
- **サイレント失敗の禁止**: バックグラウンドのハートビート等でエラーを握り潰さず、運用者がコンテナログから NFS 断や DB 異常を診断できるよう標準エラー（`eprintln!`）へ記録する。

## 3. 禁止事項（ガードレール）

- **`Cargo.lock` 不整合の放置禁止**: Dockerfile と CI は `--locked` フラグ付きでビルド・テストを実行する。`Cargo.lock` を更新・検証せずに `Cargo.toml` の依存クレートや feature を変更しない。
- **テストの弱体化・警告放置の禁止**: `#[allow(dead_code)]` 等で警告を安易に隠さず、コンパイル警告ゼロを維持する。既存の実変換テスト（PNG / JPEG / HEIC / MP4 / Live Photo / 複数音声トラック）を削除・スキップしない。

## 4. 仕様としての日本語テストと完了前検証

- 各モジュールの `#[cfg(test)] mod tests` には、何を保証するテストか日本語の doc comment（`///`）を明記し、テスト本体に `// Given:`（前提）・`// When:`（操作）・`// Then:`（期待結果）を記載して、人間が仕様網羅性を即座にレビューできるようにする。
- 変更完了時は必ず Docker テストターゲットと本番イメージビルドの両方が通ることを確認する。

```sh
docker build --target test -t tsumugi-weaver-media-test .
docker run --rm tsumugi-weaver-media-test
docker build -t tsumugi-weaver-release .
```
