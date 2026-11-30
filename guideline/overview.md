# 全体ガイドライン（weaver）

## 1. ワーカーの役割と境界

- `weaver` は写真・動画・Live Photo を閲覧用ファイルとサムネイルへ変換する専用ワーカーであり、HTTP サーバーや認証機能は持たない。
- **原本は読み取り専用**: 原本ディレクトリ（`/storage`）は絶対に書き換えない。
- **変換先の分離**: 成果物は必ず変換済みディレクトリ（`/derived` / NFS）へ書き出し、起動時に原本と同一ディレクトリでないことを検証する。

## 2. 永続キューとテスト互換性

- 変換ジョブの正本は PostgreSQL の `media` テーブルであり、Redis リストは使わない。
- `tsumugi/tests/recovery.sh` が `pg_stat_activity` 上で `query LIKE 'SELECT id, kind,%'` を監視しているため、`CLAIM_NEXT_JOB_SQL` の先頭プレフィックス（`SELECT id, kind,`）を変えない。

## 3. 依存関係とビルド互換

- Dockerfile は `cargo build --release --locked` と `cargo test --locked` を使用する。`Cargo.lock` を更新できない状態で `Cargo.toml` の依存や feature を変更しない。
- `.env` や実メディアファイル、`target/` はコミットしない。

## 4. コメントの方針

- doc comment（`//!` / `///`）やコード内コメントは日本語で統一し、設計の理由（Why）と不変条件を簡潔に残す。
