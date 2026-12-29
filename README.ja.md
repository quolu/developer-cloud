<p align="center">
  <img src="https://raw.githubusercontent.com/quolu/developer-cloud/main/.github/og.png" width="1280" alt="Developer Cloud — 夕暮れの渓谷に架かる木の橋と石造りの保管庫、広く空いた木組みの作業台で作業する2匹のエゾリス">
</p>
<p align="center"><em>広く空いた木組みの作業台と、琥珀の封蝋で守られた渓谷の石造り保管庫 — 作業中の案件だけをローカルSSDに置き、眠った開発フォルダは自宅NASへ丸ごと預けます。</em></p>

# Developer Cloud

[![CI](https://github.com/quolu/developer-cloud/actions/workflows/ci.yml/badge.svg)](https://github.com/quolu/developer-cloud/actions/workflows/ci.yml)
[![Release](https://img.shields.io/github/v/release/quolu/developer-cloud)](https://github.com/quolu/developer-cloud/releases/tag/v2.1.2)
[![License: MIT](https://img.shields.io/badge/license-MIT-blue.svg)](LICENSE)
[![Platforms](https://img.shields.io/badge/platforms-macOS%20%7C%20Windows%20%7C%20Linux-informational)](#クイックスタート)
[![Languages](https://img.shields.io/badge/languages-43-success)](#対応言語)

[English](README.md) · **日本語**

[製品紹介サイト](https://kitepon.dev/products/developer-cloud/) · [v2.1.2 をダウンロード](https://github.com/quolu/developer-cloud/releases/tag/v2.1.2) · [SHA256SUMS](https://github.com/quolu/developer-cloud/releases/download/v2.1.2/SHA256SUMS) · [仕組み](#仕組み) · [macOS の権限仕様](#macos-の権限と動作仕様) · [CHANGELOG](CHANGELOG.md) · [SECURITY](SECURITY.md) · [CONTRIBUTING](CONTRIBUTING.md) · [kitepon.dev](https://kitepon.dev/)

> **使っていない開発フォルダを自宅NASへ逃がし、開いた瞬間に元へ戻します。**
> 使っていない開発フォルダを、自宅NASや外付けドライブ上のSHA-256読み戻し検証済み単一 `.tar.zst` へ自動退避します。ローカルツリー索引により `ls` や Finder の一覧では復元せず、ファイルを開いた瞬間だけ通常のネイティブフォルダへ丸ごと戻します。外部クラウド不要・アカウント不要・テレメトリなし。

制作: [クオ](https://x.com/QLyun35332) / [kitepon.dev](https://kitepon.dev/)

---

**開発のやり方を変えずに、ローカルSSDの空き容量を確保します。** Developer Cloud は開発プロジェクトをまとめた親フォルダを見守り、指定期間アクセスがないフォルダを自宅NASのSMB共有や外付けドライブへ単一アーカイブとして退避し、ローカルから削除します。エディタ・ターミナル・AIエージェントがファイルを開いた瞬間、プロジェクト全体を通常のネイティブフォルダへ復元してそのまま作業を続けられます。

- **作業中のフォルダは100%通常のフォルダです。** APFS / NTFS / ext4 の素のディレクトリとして動作し、シンボリックリンク・実行権限・`.app` バンドル・`.git` の状態をそのまま保ちます。プレースホルダや同期クライアントの介入はありません。
- **退避先には最新コピー1つだけを置きます。** プロジェクトごとに `<project>.tar.zst`（および小さな `.meta.json`）を1組だけ保存します。履歴やゴミ箱コピーは作りません。一時ファイルへ書き出し、退避先から読み戻してSHA-256を検証し、アトミックに置換したあとでローカルフォルダを削除します。
- **ローカルツリー索引で、一覧参照では復元しません。** 3 OSすべてで、フォルダ一覧やファイル属性の問い合わせにローカルのツリー索引が応答します。`ls`・Finder・Explorer・Spotlight で眺めた拍子に復元が始まる誤動作を防ぎます。
- **外部へ1バイトも送りません。** アカウントもテレメトリも外部クラウドも使いません。ネットワーク共有のパスワードはOS標準の秘密情報ストア（Keychain / 資格情報マネージャー / Secret Service）に保存し、設定ファイルやログへは一切書き出しません。
- **標準で安全ガードが働きます。** ファイルハンドルが開いているフォルダ、シェルやプロセスのカレントディレクトリになっているフォルダ、稼働中の `git worktree` の親リポジトリ、ピン留めされたフォルダは退避しません。

| | Linux | macOS | Windows |
|---|---|---|---|
| デスクトップアプリ（トレイ / メニューバー） | 対応 | 対応 | 対応 |
| 退避中フォルダの透過インターセプト方式 | root権限不要 FUSE マウント | ループバック WebDAV マウント | Cloud Filter API |
| 追加で必要なもの | `fuse3` | なし | なし |

## クイックスタート

1. [Releases ページ](https://github.com/quolu/developer-cloud/releases/tag/v2.1.2)からお使いのOS向けパッケージをダウンロードします（ソースからのビルド手順は下記を参照してください）。
2. **Developer Cloud** を起動します。
   - **Linux**（Debian 12 / Ubuntu 22.04 以降、`glibc 2.35` 以降）: tarball を展開して `./install.sh` を実行し、アプリメニューから *Developer Cloud* を起動します。トレイアイコンには StatusNotifier ホスト（KDE、または AppIndicator 拡張入りの GNOME）が必要です。
   - **macOS**（macOS 12 以降、Apple silicon / Intel ユニバーサル）: ZIPを展開し、`Developer Cloud.app` をアプリケーションフォルダへ移して起動します（メニューバーに常駐します）。ZIP内の `devcloud` コマンドを `/usr/local/bin` へコピーするとCLIも使えます。リリース版は Developer ID で署名・Apple 公証済みのため、Gatekeeper の警告なしで開けます。
   - **Windows**（Windows 10 / 11 x64）: ZIPを展開し、`DeveloperCloud.exe` を実行します（通知領域に常駐します）。
3. 初回セットアップウィザードで、管理対象の開発フォルダ、退避先（マウント済みフォルダ、または「共有リストを取得」「フォルダを参照…」「接続テスト」付きのSMB共有）、放置期間を設定します。所要時間は約2分です。
4. そのまま常駐させておきます。ダッシュボードでは確保した空き容量を確認でき、ピン留め・今すぐ退避・今すぐ復元・一時停止（Pause）を手動で操作できます。一時停止は背景の自動退避のみを止め、退避済みフォルダを開いた際の自動復元はそのまま動作します。

画面なしの常駐やスクリプト連携には、同じ設定ファイルとローカル制御ソケットを共有する `devcloud` コマンドを使えます。

```
devcloud [config.toml] status | mirror <p> | evict <p> | hydrate <p> | pin <p> | unpin <p> | pause | resume | stop
devcloud [config.toml] serve [--evict-now <project>...]   # ウィンドウなしの常駐デーモン
```

設定ファイルはユーザーごとの標準設定フォルダ（`~/.config/devcloud`、`~/Library/Application Support/devcloud`、`%APPDATA%\devcloud`）に置かれます。全設定項目は `examples/config.toml` を参照してください。

## 対応言語

デスクトップアプリは **43言語**（ja, en, zh-Hans, zh-Hant, ko, es, es-419, fr, fr-CA, de, it, pt-BR, pt-PT, nl, ru, uk, pl, tr, vi, th, id, ms, hi, bn, ta, te, mr, gu, kn, ml, pa, ca, cs, da, el, fi, hr, hu, nb, ro, sk, sl, sv）に対応し、標準ではOSの表示言語に追従します（未対応言語の場合は英語になります）。設定画面または初回ウィザードから別の言語を選ぶと、ウィンドウもトレイも再起動なしで即時反映されます。文字描画にはOSにインストール済みのフォントを使い、egui の小型フォールバックフォントのみ同梱しています（ライセンス表記は [THIRD_PARTY_NOTICES.txt](packaging/notices/THIRD_PARTY_NOTICES.txt) を参照）。翻訳の追加・修正は `crates/devcloud-app/i18n/<id>.json` を編集し、`python3 scripts/check-i18n.py` で検証してください。

## macOS の権限と動作仕様

macOS は退避中フォルダの代わりになるローカルマウントを *ネットワークボリューム* として扱います。ターミナル・Xcode・エディタ・AIツールなど各アプリが初めて退避済みフォルダへアクセスする時、macOS から「ネットワークボリューム上のファイルへのアクセス許可」が1回だけ表示されます。「許可」を選ぶとアプリごとに記憶されます。公式リリース版はアップデート後も同じ Developer ID 署名を維持するため、更新のたびに再確認されることはありません（自前ビルドはアドホック署名のため、再ビルドのたびに確認が出ます）。

- バックグラウンドヘルパー（`launchd` ジョブや他サービスから起動されるスクリプト）には確認ダイアログが表示されず拒否されます。「システム設定 > プライバシーとセキュリティ」（ネットワークボリューム、またはフルディスクアクセス）で許可してください。
- 退避フォルダを表示していた Finder ウィンドウは、実フォルダへの置き換え時に閉じるか親フォルダへ戻ります。置き換え後に開き直してください。
- ネットワークボリューム状態のフォルダから直接開いたファイルは、最初に保存するまでタイトルバーに「ロック中」と表示されることがあります（macOS のバージョン履歴通知が出る場合もあります）。編集内容は正常に保存されます。

## 仕組み

```
トレイ / メニューバー + オンデマンドウィンドウ (devcloud-app) ─┐
devcloud CLI ──────────────────────────────────────────────────┼─ ローカル制御ソケット (0600) ─ devcloud-core
                                                               │      アクティビティDB · 安全ガード · アーカイブエンジン
OS ゲート: FUSE3 | ループバック WebDAV | Cloud Filter ──────────┘                 │
                                                                    自分のアーカイブフォルダ / SMB共有
```

放置時間は独自のアクティビティDBとツリー内の最新更新時刻（mtime）から算出するため、作業中のフォルダは放置タイマーが都度リセットされます。詳細な設計文書は `docs/`（まずは `docs/architecture.md`）を参照してください。

## ビルドとテスト

Rust 1.89 以降が必要です。Linux でも GTK / WebKit / AppIndicator の開発パッケージは不要です。

```
cargo test --workspace                                                        # Linux
cargo test -p devcloud-core -p gate-macos -p devcloud -p devcloud-app         # macOS
cargo test -p devcloud-core -p gate-windows -p devcloud -p devcloud-app       # Windows
sh packaging/linux/package.sh | sh packaging/macos/build-app.sh | packaging\windows\build.ps1
```

`scripts/e2e-*` は一時フォルダ上で実環境の結合チェックを実行します（開発フォルダには一切触れません）。`scripts/check-licenses.py` と `scripts/check-leaks.sh` がCIの衛生ゲートを担います。

## 注意事項と既知の制約

- **macOS**: 実際の呼び出し元プロセスが `webdavfs_agent` の背後に隠れるため、プロセス単位のスキャナフィルタは設けていません。`nobrowse` と `.metadata_never_index` スタブにより Spotlight / Finder のインデックス対象から外し、さらに `.git` の読み取りは対象プロジェクト内に作業ディレクトリを持つプロセスがある間だけ復元することで、Xcode や IDE のバックグラウンド Git スキャナによる誤復元を防いでいます（それ以外のファイルを開いた場合は従来通り復元します）。
- **Windows**: `FILE_SHARE_DELETE` フラグ付きで開かれたファイルハンドルは使用中チェックで検出されません。
- **上流ライブラリの既知制約**: Linux では無効ボタンがスクリーンリーダー上「有効」と報告される場合があります（`accesskit_atspi_common` 0.18.1 の仕様）。Linux のテキスト入力欄は AT-SPI EditableText を公開しないため、音声コントロールの set-value は数値欄のみで動作します。macOS のトレイアイコンは `tray-icon` 0.28 の仕様上アクセシブル名を持てません（ツールチップは設定済みです）。
- **復元中の書き込み保全**: 復元処理の途中に書き込まれたファイルは、プロジェクト内へ統合されるか、同名競合時に `<state フォルダの staging>/recovered/` へ保全されます。`...-evict` はアーカイブ後に変更が入ったため削除せず残したフォルダ、`...-leftover` は中断された復元コピーです（プロジェクトが完全に復元できていれば削除可能です）。
- MITライセンスに基づくクリーンルーム実装です（他プロジェクトの参照は挙動確認のみ）。

ライセンス: [MIT](LICENSE)（同梱フォントの権利表記: [packaging/notices/THIRD_PARTY_NOTICES.txt](packaging/notices/THIRD_PARTY_NOTICES.txt)） · コントリビューション: [CONTRIBUTING.md](CONTRIBUTING.md) · セキュリティ報告: [SECURITY.md](SECURITY.md) · 変更履歴: [CHANGELOG.md](CHANGELOG.md)
