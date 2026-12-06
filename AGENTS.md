# AGENTS.md

このリポジトリ（`weaver`）で作業するときは、**作業内容に応じて以下のガイドラインを最初に読んでから**着手してください。

## ガイドライン一覧

| 作業内容 | 最初に読むファイル |
|---|---|
| すべての作業（必読） | [`guideline/overview.md`](./guideline/overview.md) |
| AI コーディング時の原則・不変条件・禁止事項（必読） | [`guideline/ai-coding.md`](./guideline/ai-coding.md) |
| Rust 実装・メディア変換・ストレージ・キュー処理 | [`guideline/rust.md`](./guideline/rust.md) |
| コードレビュー・リファクタリング・PR 前の最終確認 | [`guideline/review.md`](./guideline/review.md) |

## 作業完了前の必須チェック

変更を終えたら、Docker テストターゲットでコンパイル警告ゼロかつ全テスト通過を確認してください。

```sh
docker build --target test -t tsumugi-weaver-media-test .
docker run --rm tsumugi-weaver-media-test
```
