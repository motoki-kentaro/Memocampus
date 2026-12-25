# MHTML 保存失敗通知の実機確認手順（PO 用）

拡張機能 v0.2.1 は PO 判断で公開前の実機 UAT を省略した。Chrome Web Store 公開後のドッグフーディングで以下を確認する。結果は未確認であり、v0.2.0 の UAT-12 とは別に記録する。[残存事項と確認方針](extension-v0.2.1.md)も参照する。

## 準備と判定

- 新規のテスト用 Chrome プロファイル A・B のみに対象ビルドを読み込み、拡張機能をピン留めする。動作確認済みの Native Host と OS・Chrome の通知許可を用意する。実利用のプロファイル、Vault、鍵は使用しない。
- A と B でそれぞれ別の空のテスト Vault を作成・選択し、Privacy 設定で「このプロファイルで記憶を開始する」を押す。A の切り替え先にも専用の空 Vault を用意する。通常ウィンドウで記録中、警告なし、アイコンに「!」なし、Page の通知欄なしを確認する。
- 操作ごとに時刻、トースト、アイコンとそのツールチップ、通知総数・未読数、理由、短縮識別子を記録する。「!」は警告の合算。他の警告がある場合は最後の未読を解消しても「!」が残り、ツールチップからページ保存の理由だけが消えればよい。試験条件を作れなかった項目は未確認とする。

## 合成ページの用意

空の試験用フォルダーで次を uat.py として保存し Python 3 で実行する。127.0.0.1 のみで待ち受け、ディスクのファイルは配信しない。ポート使用中なら番号を変える。終了は Ctrl+C。

~~~python
from http.server import BaseHTTPRequestHandler, ThreadingHTTPServer
from time import sleep

class Handler(BaseHTTPRequestHandler):
    def do_GET(self):
        path = self.path.split("?")[0]
        self.send_response(200)
        self.send_header("Cache-Control", "no-store")
        self.send_header("Content-Type", "text/html; charset=utf-8")
        self.end_headers()
        self.wfile.write(b"<!doctype html><title>Memo-UAT</title><h1>Memo-UAT</h1>")
        if path == "/slow":
            self.wfile.write(b"<p>Save while loading</p>" + b" " * 8192)
            self.wfile.flush()
            sleep(60)
            self.wfile.write(b"<p>Finished</p>")
        elif path == "/large":
            block = b"<div hidden>" + b"x" * (1024 * 1024) + b"</div>"
            for _ in range(130):
                self.wfile.write(block)
            self.wfile.write(b"<p>Finished 130 MiB</p>")
        else:
            self.wfile.write(b"""<img width="100" height="100" alt="SVG"
              src="data:image/svg+xml,%3Csvg%20xmlns='http://www.w3.org/2000/svg'%20width='100'%20height='100'%3E%3Crect%20width='100'%20height='100'%20fill='red'/%3E%3C/svg%3E">
              <canvas width="100" height="100"></canvas><script>
              const c=document.querySelector('canvas'), ctx=c.getContext('2d');
              ctx.fillStyle='blue'; ctx.fillRect(0,0,100,100);
              const png=new Image(); png.src=c.toDataURL(); c.replaceWith(png);
              </script>""")

ThreadingHTTPServer(("127.0.0.1", 18765), Handler).serve_forever()
~~~

以下のパスは http://127.0.0.1:18765 を基準とする。まず / で赤と青の四角を確認する。本文を右クリックして「Memocampusにページを保存」を選び、成功と Page 検索を確認する。

## 確認項目

1. **失敗と自動更新**。A の通常ウィンドウを2つ開き、それぞれ Side Panel の Page を表示する。/slow の見出し表示後、読み込み中に本文からページ保存する。完了まで60秒の猶予がある。ページ変更による中止トースト、未読1件、「!」を確認する。再読込やパネルの開き直しなしで両方に表示されること。時刻を変えてもう一度失敗させ、未読2件を確認する。タブ往復や通知欄の展開で既読にならないこと。保存先確認前の失敗では識別子は不明となる。
2. **再現条件**。読み込み完了後には成功し得るため、失敗しなければ /slow を再読み込みして早めに操作する。保存開始直後の再読み込みも競合依存であり、失敗を保証しない。タイミングに依存しない代替は手順6のサイズ超過。
3. **成功・同期**。/ の通常保存が成功しても未読2件が残ること。設定画面の Vault 設定リンクから開いた sidepanel.html#settings のタブで Page に移動し、1件を既読にする。既読理由が残り両ウィンドウで未読1件となること。
4. **再起動・分離**。Worker の開発者ツールを閉じて非稼働を確認し、パネルを開き直す。次に Chrome を完全終了し再起動する。両方で既読1件、未読1件と「!」が復元されること。B に A の通知がないこと。設定リンク経由で残る未読を削除し、既読だけが残り、他の警告がなければ消灯すること。既読も削除して欄が消えること。保存済みページの検索、書き出し、履歴に変化がないこと。
5. **キーボード**。再び複数件用意し、Tab、Shift+Tab、Enter、Space で展開・既読化・削除する。読み上げで操作名、日時、行の区別を確認する。既読後は同じ行の削除、削除後は次の行または前の行、最後の行を削除したら Page 検索へ移ること。別窓で更新しても検索入力中のフォーカスと文字列が維持されること。日英、狭い幅、ライト・ダークで確認する。
6. **サイズ超過と Vault**。十分な空きメモリのある試験機のみで /large を開き、Finished 130 MiB と読み込み完了を確認して保存する。HTML に合計130 MiB の文字列が入る。判定対象は Chrome が生成した MHTML で、空または上限128 MiB超の理由を確認する。Chrome 側の取得失敗やタイムアウトはサイズ超過の確認には数えない。保存先確認後の短縮識別子を控え、A の別テスト Vault に切り替えても変わらないこと。設定画面との直接照合は対象外。最後の未読を既読にして消灯を確認する。
7. **画像警告**。/ の赤い四角を右クリックし拡張機能の画像保存を選ぶ。非対応 SVG の警告を確認する。/slow で未読を作り、最後の未読を既読化しても画像警告が残ること。青い四角の PNG 保存に成功すると画像警告が消えること。
8. **Privacy とキュー**。別の新規試験プロファイルで Vault を選択し、記録開始前のまま通常ページを開く。Privacy 警告をツールチップで確認してから /slow で失敗させ、最後の未読を既読化する。Privacy 警告だけが残り、記録開始後に状態を再確認すると解消すること。キュー警告がある場合も同じ基準で判定する。実データの破損やキューの改変で警告を作らない。Vault 未設定を試す場合も別の新規プロファイルで行い、点灯のみで判定しない。
9. **情報最小化**。Privacy で自動記録禁止とした合成 URL を閲覧するだけでは通知が増えないこと。手動保存は自動記録判定の対象外。テスト用拡張機能の pageSaveFailures のみを確認し、URL、タイトル、パス、エラー原文、完全な Vault トークンを含まないこと。

## 保持と障害時の注意

通知はプロファイル単位で削除まで保持し、上限や期限は設けない。保存先は page_save_opened で確認したファイル識別ハッシュの先頭12桁で、アクセス制御には使わない。

旧版の storage.session は[拡張機能の更新時に消去される](https://developer.chrome.com/docs/extensions/reference/api/storage)。通常の更新で旧版の失敗は引き継がれない。互換処理はセッションコードが実際に残る場合だけ動き、日時と保存先は補完しない。

読み取り不能時は状態不明を警告し、次の正常な読み取りで再判定する。新規失敗通知を記録できなかった場合はトーストを試行し、同じ Worker で次の通知一覧書き込みが成功するまで一時警告を出す。未保存分は再送せず、Worker 停止後はこの警告も復元できない。

## F-07 手動保存の対象外通知（日本語・英語で確認）

1. 警告のない試験プロファイルで、Chrome が拡張機能の右クリックメニューを許可する対象外ページを開く。例として chrome://settings を試す。メニューが出なければ、試験用フォルダーの無害な HTML を file:// で開き、必要な場合のみ試験用拡張機能のファイル URL アクセスを一時許可する。Chrome が要求自体を許可しないケースは未確認と記録する。
2. ページ保存を明示的に選ぶ。通常優先度の情報トーストが1回表示され、タイトルは Memocampus、本文は日本語で「保存対象外でした。」、英語で「This page is not eligible for saving.」となる。保存成功・失敗の表示、バッジ点灯、Page の通知追加、pageSaveFailures への書き込みがないこと。
3. 試験プロファイルのみで拡張機能のシークレットモード実行を一時許可する。シークレットウィンドウで合成ページ / を開き、同じ手動操作と結果を確認する。確認後は一時的な許可を元に戻す。
4. 通常窓の /slow で実際の未読失敗を作り、赤い SVG の保存で画像警告も作る。対象外の手動操作を繰り返し、未読数、理由、既存警告と「!」が変化しないことを確認する。シークレット実行許可の変更で拡張機能が再読み込みされる場合は、許可変更後に警告を準備する。
5. 通常窓で Privacy により自動記録が除外される合成 URL を閲覧するだけでは、情報・失敗のどちらのトーストも出ないことを確認する。
