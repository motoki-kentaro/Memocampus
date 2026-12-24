# Memocampus Chrome Extension v0.2.1

## リリースノート案（日本語）

MHTML の保存に失敗すると、Page タブに通知が残ります。次の保存が成功しても、未読の通知がある間はアイコンの「!」が消えません。通知を開いて理由を確認し、1件ずつ既読にしたり、通知だけを削除したりできます。他の警告がある場合も「!」は表示されます。

通知は Chrome プロファイルごとに保存され、ページのタイトルや URL は含みません。保存対象外のページやシークレットウィンドウで手動保存を選んだ場合は「保存対象外でした。」とだけ表示します。

拡張機能のみの更新です。Windows アプリ v0.2.0 はそのままお使いください。旧版の一時的な失敗表示は更新時に引き継がれません。

## Release notes draft (English)

When an MHTML save fails, you can now find the notification in the Page tab. The toolbar “!” stays on while any notification is unread, even after a successful save. Review the reason, mark individual notifications as read, or delete them without affecting saved pages. Other warnings can also keep “!” on.

Notifications stay in the current Chrome profile and omit page titles and URLs. If you request a manual save on an unsupported page or in an Incognito window, you’ll see only “This page is not eligible for saving.”

This update is for the extension only. Keep using Windows app v0.2.0. Temporary failure notices from the previous version do not carry over during the update.

## PO 向け配布記録（ストア掲載文の対象外）

- 対象は fcf1b15 に対する拡張機能の版更新。Native Host、Windows Installer、MCP Server、Tray は v0.2.0 を維持する。Windows 製品の再配布は行わない。配布基盤のローカル検証用ビルドは配布対象外。
- 独立レビュー Round 2 は PASS WITH NOTES でクローズ。PO 判断で公開前の実機 UAT を省略した。実機合格を意味しない。Chrome Web Store 公開後に[確認手順](mhtml-failure-uat.md)を使い、テスト用プロファイルと Vault でドッグフーディングする。ストアへの提出・公開と実機確認は未実施。
- Node.js v24.22.1 で Extension 1,244 件成功、失敗 0 件。連携試験は実 Host が必要な 8 件、実 Host と MCP が必要な 8 件の計 16 件をスキップ。README・リリース文書・ZIP 回帰は 38 件成功。
- バージョン分離前は Windows 配布の静的検査が 0.2.0 固定のため 1 件失敗した。分離後は拡張機能 0.2.1 と Windows 製品 0.2.0 の組み合わせでローカル静的検査を通過。GitHub Actions 上の実行は未確認。
- 今回の予定タグは `extension-v0.2.1`。今後は拡張機能に `extension-vX.Y.Z`、Windows 製品に `vX.Y.Z` を使用する。既存の `v0.2.0` は統合リリースとして維持する。タグの push による Windows ビルドや自動公開はない。[配布手順](../installer/README.md#versions)を参照。

### Chrome Web Store 提出用 ZIP

リポジトリルートで既存の単独パッケージスクリプトを使う。出力先は毎回新規とする。

~~~powershell
$out = Join-Path $env:TEMP ("memocampus-021-" + [guid]::NewGuid().ToString("N"))
node scripts/package-extension.mjs --out $out --expect-version 0.2.1
if ($LASTEXITCODE -ne 0) { throw "Extension packaging failed" }
$zip = Join-Path $out "memocampus-extension-0.2.1.zip"
Get-FileHash -Algorithm SHA256 -LiteralPath $zip
Get-Content -LiteralPath "$zip.sha256"
~~~

一時コピーだけを product に切り替える。作業ツリーの host-config.js は変更しない。生成した ZIP と照合用 .sha256 を区別し、既存ストア項目 cdklofjfcjagkaclekmicliailmlnfla の提出対象は ZIP のみ。

今回のローカル検証では 2 回の出力が一致した。72 ファイルの一覧・内容、CRC、manifest の版、product プロファイルとチェックサムを照合済み。SHA-256 は次のとおり。

~~~text
ba830e15097776b73c48b50e7d042c693be200e77316b04336b690a15b5f8e4a  memocampus-extension-0.2.1.zip
~~~

### Round 2 の残存事項

| ID | 状態・影響 | 公開後の確認・フォロー |
|---|---|---|
| N-01 LOW | タブ情報・URL 不足、シークレット状態不明では ERROR トーストだけが出て、失敗一覧やバッジに残らない。プライバシーを優先。実 Chrome での頻度は不明。 | 発生の有無を確認し、ページ情報は収集しない。 |
| N-02 LOW | 既読化後のボタン位置とフォーカス移動により、ダブルクリックや Enter 長押しで同じ通知や次の通知を誤削除する可能性がある。実機未確認。保存済みページは消えない。 | 合成通知で連続操作を試し、再現時は入力抑制を検討する。 |
| N-03 INFO | 通知の書き込み失敗後、通常の MHTML 保存成功だけでは一時警告を消さない動作は独立試験で確認済み。この挙動を壊す変更を現行の自動テストが検出できない。 | 次回の関連テスト変更時に、通常保存を成功させても一時警告が残る試験を追加する。 |
