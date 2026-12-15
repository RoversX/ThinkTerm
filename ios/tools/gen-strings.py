#!/usr/bin/env python3
"""Build ios/Resources/strings.json, the app's string tables.

The prototype's tables (research/mobile-ui/i18n.js) are the source for the
keys it already had; EXTRA below carries the keys only the Swift app needs,
in the same five languages. research/ is not in the repository, so the
merged JSON is what ships. Keep its app-only keys when refreshing the
prototype translations, then apply EXTRA.

    python3 ios/tools/gen-strings.py
"""

import json
import os
import re
import sys

HERE = os.path.dirname(os.path.abspath(__file__))
ROOT = os.path.dirname(os.path.dirname(HERE))
PROTO = os.path.join(ROOT, "research", "mobile-ui", "i18n.js")
OUT = os.path.join(ROOT, "ios", "Resources", "strings.json")

LANGS = ["en-US", "zh-CN", "ja-JP", "fr-FR", "de-DE"]

# Keys the phone app has and the prototype never had. Same order as LANGS.
EXTRA = {
    # A host's other addresses, raced with its hostname (the host form, its
    # row and page, and the key question when another address showed it)
    "f.others": ["Other addresses", "其他地址", "その他のアドレス", "Autres adresses", "Weitere Adressen"],
    "f.others.foot": ["Tried after the hostname, and the first to answer is used: a LAN address, a public one with its port (203.0.113.7:2222), a tailnet name. Separate them with commas. The host key is checked the same way at each.", "在主机名之后尝试，谁先连通就用谁：内网地址、带端口的外网地址（203.0.113.7:2222）、tailnet 名字。用逗号分隔。每个地址都按同一个主机密钥核对。", "ホスト名の後に試し、最初に応答したものを使います：LAN のアドレス、ポート付きの公開アドレス（203.0.113.7:2222）、tailnet の名前。カンマで区切ります。ホスト鍵はどのアドレスでも同じように確認します。", "Essayées après le nom d’hôte ; la première qui répond est utilisée : une adresse du réseau local, une adresse publique avec son port (203.0.113.7:2222), un nom du tailnet. Séparez-les par des virgules. La clé de l’hôte est vérifiée de la même façon pour chacune.", "Werden nach dem Hostnamen versucht, die erste Antwort wird genommen: eine LAN-Adresse, eine öffentliche mit Port (203.0.113.7:2222), ein Tailnet-Name. Durch Kommas getrennt. Der Hostschlüssel wird bei jeder gleich geprüft."],
    "reached.at": ["at %@", "连到 %@", "%@ に接続", "à %@", "unter %@"],
    "hostkey.approve.shownat": ["This key came from %@, one of the host’s other addresses, not its hostname. Approve it only if that address is this host.", "这个密钥来自其他地址 %@，不是主机名。只有确认这个地址就是这台主机时才批准。", "この鍵はホスト名ではなく、その他のアドレスの %@ から届きました。そのアドレスがこのホストである場合にだけ承認してください。", "Cette clé vient de %@, l’une des autres adresses de l’hôte, et non de son nom d’hôte. Ne l’acceptez que si cette adresse est bien cet hôte.", "Dieser Schlüssel kam von %@, einer der weiteren Adressen des Hosts, nicht vom Hostnamen. Bestätigen Sie ihn nur, wenn diese Adresse dieser Host ist."],
    "chat.maybe_sent": ["This may have been sent already. Send it again only if it didn't arrive.", "这条可能已经发出去了，确认对方没收到再发。", "すでに送信された可能性があります。届いていない場合だけ送り直してください。", "Ce message est peut-être déjà parti. Renvoyez-le seulement s'il n'est pas arrivé.", "Das wurde vielleicht schon gesendet. Erneut senden nur, wenn es nicht ankam."],
    # The chat's file and picture viewer
    "chat.file.loading": ["Opening…", "正在打开…", "開いています…", "Ouverture…", "Wird geöffnet…"],
    "chat.file.failed": ["Couldn't open this file", "打不开这个文件", "このファイルを開けません", "Impossible d’ouvrir ce fichier", "Datei kann nicht geöffnet werden"],
    "chat.file.copy_path": ["Copy path", "复制路径", "パスをコピー", "Copier le chemin", "Pfad kopieren"],
    # The end of a turn: "Worked for 2m 49s · done 2:50 PM"
    "chat.note.done": ["done %@", "%@ 完成", "%@ 完了", "terminé à %@", "fertig um %@"],
    "perf.timeline": ["Activity timeline", "活动时间线", "アクティビティのタイムライン", "Chronologie de l’activité", "Aktivitätsverlauf"],
    "perf.launch": ["Launch", "启动", "起動", "Démarrage", "Start"],
    "perf.media": ["Media", "媒体", "メディア", "Médias", "Medien"],
    "perf.files": ["Files", "文件", "ファイル", "Fichiers", "Dateien"],
    "perf.subtasks": ["Subtasks", "子任务", "サブタスク", "Sous-tâches", "Unteraufgaben"],
    "perf.menu": ["Menu", "菜单", "メニュー", "Menu", "Menü"],
    "perf.unknown": ["Unknown", "未知", "不明", "Inconnu", "Unbekannt"],
    "perf.streaming": ["Streaming reply", "正在流式回复", "返信を受信中", "Réponse en cours de réception", "Antwort wird übertragen"],
    "perf.blocked": ["Waiting for input", "等待输入", "入力待ち", "En attente de saisie", "Wartet auf Eingabe"],
    "perf.problem": ["Error", "出错", "エラー", "Erreur", "Fehler"],
    "perf.cellular": ["Cellular", "蜂窝网络", "モバイル通信", "Réseau mobile", "Mobilfunk"],
    "perf.wired": ["Wired", "有线网络", "有線", "Réseau filaire", "Kabelnetz"],
    "perf.othernet": ["Other network", "其他网络", "その他のネットワーク", "Autre réseau", "Anderes Netzwerk"],
    "perf.main": ["Main thread %@%%", "主线程 %@%%", "メインスレッド %@%%", "Thread principal %@ %%", "Hauptthread %@ %%"],
    "perf.thermal": ["Thermal", "温控", "熱状態", "État thermique", "Wärmezustand"],
    "perf.lowpower": ["Low power", "低电量模式", "低電力モード", "Économie d’énergie", "Stromsparmodus"],
    "perf.charge": ["Power source", "供电状态", "電源状態", "Alimentation", "Stromversorgung"],
    "perf.on": ["On", "开", "オン", "Activé", "Ein"],
    "perf.omitted": ["%@ intermediate changes omitted", "省略 %@ 次中间变化", "途中の変更 %@ 件を省略", "%@ changements intermédiaires omis", "%@ Zwischenänderungen ausgelassen"],
    "perf.updates": ["Chat snapshots %@ · reply updates %@", "聊天快照 %@ 次 · 回复增量 %@ 次", "チャット全体 %@ 回 · 差分 %@ 回", "Instantanés %@ · mises à jour de réponse %@", "Chat-Snapshots %@ · Antwortaktualisierungen %@"],
    "perf.record": ["Record performance", "记录性能", "パフォーマンスを記録", "Enregistrer les performances", "Leistung aufzeichnen"],
    "perf.title": ["Recent performance", "近期性能", "最近のパフォーマンス", "Performances récentes", "Aktuelle Leistung"],
    "perf.mean": ["Average CPU", "平均 CPU", "平均 CPU", "CPU moyen", "CPU im Mittel"],
    "perf.peak": ["Peak interval CPU", "最高区间 CPU", "区間最大 CPU", "Pic CPU par intervalle", "Höchste Intervall-CPU"],
    "perf.memory": ["Peak memory footprint", "最高内存占用", "最大メモリ使用量", "Empreinte mémoire maximale", "Höchster Speicherbedarf"],
    "perf.clear": ["Clear Performance History", "清除性能记录", "パフォーマンス記録を消去", "Effacer l’historique des performances", "Leistungsverlauf löschen"],
    "perf.clear.confirm": ["Delete all performance recordings on this device?", "删除此设备上的全部性能记录？", "この端末のパフォーマンス記録をすべて削除しますか？", "Supprimer tous les relevés de performances de cet appareil ?", "Alle Leistungsaufzeichnungen auf diesem Gerät löschen?"],
    "perf.clear.failed": ["Couldn’t clear performance history", "无法清除性能记录", "パフォーマンス記録を消去できませんでした", "Impossible d’effacer l’historique des performances", "Leistungsverlauf konnte nicht gelöscht werden"],
    "perf.copy": ["Copy performance report", "复制性能报告", "パフォーマンスレポートをコピー", "Copier le rapport de performances", "Leistungsbericht kopieren"],
    "perf.wait": ["The first reading takes about 30 seconds of foreground use.", "在前台使用约 30 秒后会出现第一条记录。", "最初の記録はフォアグラウンドで約30秒使用すると表示されます。", "La première mesure apparaît après environ 30 secondes au premier plan.", "Die erste Messung erscheint nach etwa 30 Sekunden im Vordergrund."],
    "perf.foot": ["When enabled, sampled on this device about every 30 seconds in the foreground. Keeps the latest 240 readings from the past day. CPU of 100% is one core.", "开启后，前台使用时约每 30 秒在本机采样，保留过去一天内最近的 240 条记录。CPU 100% 相当于占满一个核。", "有効にすると、フォアグラウンドで約30秒ごとに端末内で測定し、過去24時間の最新240件を保持します。CPU 100%は1コア分です。", "Si activé, mesures locales environ toutes les 30 secondes au premier plan. Les 240 dernières mesures des dernières 24 heures sont conservées. 100 % de CPU correspond à un cœur.", "Wenn aktiviert: lokale Messung etwa alle 30 Sekunden im Vordergrund. Die letzten 240 Messungen aus den vergangenen 24 Stunden werden gespeichert. 100 % CPU entspricht einem Kern."],
    # common
    "ok": ["OK", "好", "OK", "OK", "OK"],
    "copy": ["Copy", "复制", "コピー", "Copier", "Kopieren"],
    "p.layout": ["Layout", "布局", "レイアウト", "Disposition", "Layout"],
    "project.new": ["New project", "新建项目", "新規プロジェクト", "Nouveau projet", "Neues Projekt"],
    "sidebar": ["Sidebar", "侧栏", "サイドバー", "Barre latérale", "Seitenleiste"],
    # The top bar's split button on a wide screen
    "split": ["Split", "分屏", "分割", "Diviser", "Teilen"],
    # The chat's way to the terminal under it
    "chat.terminal": ["Show the terminal", "显示终端", "ターミナルを表示", "Afficher le terminal", "Terminal anzeigen"],
    # The model sheet's title
    "chat.model.pick": ["Select Model", "选择模型", "モデルを選択", "Choisir le modèle", "Modell wählen"],
    # A way out of a page with no other: a picture shown big
    "close": ["Close", "关闭", "閉じる", "Fermer", "Schließen"],
    # Threads home's view, picked at its head
    "home.view.pick": ["Choose a View", "切换视图", "表示を選択", "Choisir une vue", "Ansicht wählen"],
    "home.view.repos": ["By Project", "按项目", "プロジェクト別", "Par projet", "Nach Projekt"],
    "home.view.repos.all": ["All computers", "所有电脑", "すべてのコンピューター", "Tous les ordinateurs", "Alle Computer"],
    "space.new": ["New Space", "新建 Space", "新しい Space", "Nouveau Space", "Neuer Space"],
    "space.delete.body": ["The tabs of its threads close and the programs in them end.", "它里面会话的标签会关闭，其中的程序会结束。", "そのスレッドのタブが閉じ、中のプログラムは終了します。", "Les onglets de ses fils se ferment et les programmes qu’ils contiennent s’arrêtent.", "Die Tabs seiner Threads werden geschlossen und die Programme darin beendet."],
    # The desktop's tooltip-sidebar-thread-search, with this app's word for a thread.
    "thread.find": ["Find Thread", "查找会话", "セッションを検索", "Rechercher une session", "Thread finden"],
    "thread.find.none": ["No thread matches", "没有匹配的会话", "一致するセッションはありません", "Aucune session ne correspond", "Kein Thread passt"],
    "keyboard.incognito": ["Incognito keyboard", "无痕键盘", "シークレット キーボード", "Clavier incognito", "Inkognito-Tastatur"],
    "thread.delete.title": ["Delete “%@”?", "删除“%@”？", "「%@」を削除しますか？", "Supprimer « %@ » ?", "„%@“ löschen?"],
    "thread.delete.body": [
        "Its tabs close and the programs in them end.",
        "它的标签会关闭，其中的程序会结束。",
        "タブは閉じられ、実行中のプログラムは終了します。",
        "Ses onglets se ferment et les programmes qu’ils contiennent s’arrêtent.",
        "Seine Tabs werden geschlossen und die Programme darin beendet.",
    ],
    "more": ["More…", "更多…", "その他…", "Plus…", "Mehr…"],
    "rename": ["Rename", "重命名", "名前を変更", "Renommer", "Umbenennen"],
    "none": ["None", "无", "なし", "Aucun", "Keine"],
    "optional": ["Optional", "可选", "任意", "Facultatif", "Optional"],
    # hosts
    "host.autoconnect": ["Connect automatically", "自动连接", "自動接続", "Connexion automatique", "Automatisch verbinden"],
    "hosts.nomatch.q": [
        "No hosts match “%@”.",
        "没有匹配“%@”的主机。",
        "「%@」に一致するホストはありません。",
        "Aucun hôte ne correspond à « %@ ».",
        "Keine Hosts passen zu „%@“.",
    ],
    "host.delete.title": [
        "Delete this host?",
        "删除这台主机？",
        "このホストを削除しますか？",
        "Supprimer cet hôte ?",
        "Diesen Host löschen?",
    ],
    "host.delete.confirm": ["Delete %@", "删除 %@", "%@ を削除", "Supprimer %@", "%@ löschen"],
    "host.delete.body": [
        "Its saved key or password is removed from the Keychain too.",
        "保存的密钥或密码也会一并从钥匙串里删掉。",
        "保存された鍵やパスワードもキーチェーンから削除されます。",
        "Sa clé ou son mot de passe enregistré est aussi retiré du trousseau.",
        "Der gesicherte Schlüssel oder das Passwort wird ebenfalls aus dem Schlüsselbund entfernt.",
    ],
    "host.copysuffix": [" copy", " 副本", " のコピー", " copie", " Kopie"],
    "badge.key": ["key", "密钥", "鍵", "clé", "Schlüssel"],
    "badge.password": ["password", "密码", "パスワード", "mot de passe", "Passwort"],
    # host editor
    "f.method": ["Method", "方式", "方式", "Méthode", "Methode"],
    "key.paste": [
        "Paste from clipboard",
        "从剪贴板粘贴",
        "クリップボードから貼り付け",
        "Coller depuis le presse-papiers",
        "Aus der Zwischenablage einsetzen",
    ],
    "key.import": ["Import file…", "导入文件…", "ファイルを読み込む…", "Importer un fichier…", "Datei importieren…"],
    "key.generate": [
        "Generate new key",
        "生成新密钥",
        "新しい鍵を生成",
        "Générer une nouvelle clé",
        "Neuen Schlüssel erzeugen",
    ],
    "key.pastetext": [
        "Paste key text",
        "粘贴密钥文本",
        "鍵のテキストを貼り付け",
        "Coller le texte de la clé",
        "Schlüsseltext einsetzen",
    ],
    "key.passphrase": [
        "Key passphrase (if any)",
        "密钥口令（如果有）",
        "鍵のパスフレーズ（あれば）",
        "Phrase secrète de la clé (le cas échéant)",
        "Schlüssel-Passphrase (falls vorhanden)",
    ],
    "key.loaded": ["Key loaded", "已载入密钥", "鍵を読み込みました", "Clé chargée", "Schlüssel geladen"],
    "key.loaded.ed25519": [
        "ed25519 key loaded",
        "已载入 ed25519 密钥",
        "ed25519 鍵を読み込みました",
        "Clé ed25519 chargée",
        "ed25519-Schlüssel geladen",
    ],
    "key.stored": ["Key stored", "密钥已保存", "鍵は保存済み", "Clé enregistrée", "Schlüssel gesichert"],
    "key.none": ["No key yet", "还没有密钥", "鍵がありません", "Pas encore de clé", "Noch kein Schlüssel"],
    "key.copypub": [
        "Copy public key",
        "复制公钥",
        "公開鍵をコピー",
        "Copier la clé publique",
        "Öffentlichen Schlüssel kopieren",
    ],
    "key.authorized": [
        "Add this line to ~/.ssh/authorized_keys on the host.",
        "把这行加到主机的 ~/.ssh/authorized_keys 里。",
        "この行をホストの ~/.ssh/authorized_keys に追加してください。",
        "Ajoutez cette ligne à ~/.ssh/authorized_keys sur l’hôte.",
        "Fügen Sie diese Zeile auf dem Host in ~/.ssh/authorized_keys ein.",
    ],
    "key.importfailed": [
        "Import failed",
        "导入失败",
        "読み込みに失敗しました",
        "Échec de l’import",
        "Import fehlgeschlagen",
    ],
    "key.notext": [
        "That file is not readable as text.",
        "这个文件不是可读的文本。",
        "そのファイルはテキストとして読めません。",
        "Ce fichier n’est pas lisible comme du texte.",
        "Diese Datei ist nicht als Text lesbar.",
    ],
    # A host's private key handed out as a file, after the phone's own check
    # (HostEditView.swift, HostEditScreen.kt, key_export.rs)
    "key.export": ["Export private key…", "导出私钥…", "秘密鍵を書き出す…", "Exporter la clé privée…", "Privaten Schlüssel exportieren…"],
    "key.exported": ["Private key exported", "私钥已导出", "秘密鍵を書き出しました", "Clé privée exportée", "Privater Schlüssel exportiert"],
    "key.export.check": ["Confirm it’s you to export the private key", "验证身份以导出私钥", "本人確認して秘密鍵を書き出します", "Confirmez votre identité pour exporter la clé privée", "Bestätigen Sie Ihre Identität, um den privaten Schlüssel zu exportieren"],
    "key.export.title": ["Export private key", "导出私钥", "秘密鍵を書き出す", "Exporter la clé privée", "Privaten Schlüssel exportieren"],
    "key.export.body": ["Anyone who has this file can sign in wherever this key is allowed. A passphrase locks the file: ssh asks for it when the key is used.", "拿到这个文件的人，在这把密钥能登录的地方都能登录。设个口令就能把文件锁上：用这把密钥时 ssh 会先问口令。", "このファイルを持つ人は、この鍵が許可されている場所ならどこにでもサインインできます。パスフレーズを付けるとファイルはロックされ、鍵を使うときに ssh がそれを尋ねます。", "Quiconque a ce fichier peut se connecter partout où cette clé est autorisée. Une phrase secrète verrouille le fichier : ssh la demande quand la clé sert.", "Wer diese Datei hat, kann sich überall anmelden, wo dieser Schlüssel erlaubt ist. Eine Passphrase sperrt die Datei: ssh fragt danach, wenn der Schlüssel benutzt wird."],
    "key.export.passphrase": ["Passphrase for the file", "文件口令", "ファイルのパスフレーズ", "Phrase secrète du fichier", "Passphrase für die Datei"],
    "key.export.repeat": ["Repeat passphrase", "再输一遍口令", "パスフレーズを再入力", "Répéter la phrase secrète", "Passphrase wiederholen"],
    "key.export.differ": ["The passphrases differ.", "两次输入的口令不一样。", "パスフレーズが一致しません。", "Les phrases secrètes diffèrent.", "Die Passphrasen stimmen nicht überein."],
    "key.export.open": ["Without a passphrase, the file is saved unlocked.", "不设口令，文件就不加锁保存。", "パスフレーズがなければ、ファイルはロックせずに保存されます。", "Sans phrase secrète, le fichier est enregistré sans verrou.", "Ohne Passphrase wird die Datei ungesperrt gespeichert."],
    "key.export.locked": ["This key has its own passphrase, and the file keeps that lock.", "这把密钥本来就有口令，导出的文件照样锁着。", "この鍵には独自のパスフレーズがあり、ファイルもそのままロックされます。", "Cette clé a sa propre phrase secrète, et le fichier garde ce verrou.", "Dieser Schlüssel hat eine eigene Passphrase, und die Datei bleibt damit gesperrt."],
    "key.export.sk": ["The secret stays on the security key: this file only points to it, and signs in only with that key at hand.", "真正的私钥在安全钥匙里：这个文件只是指向它，要有那把钥匙在手边才能登录。", "秘密はセキュリティキーの中にあります。このファイルはそれを指すだけで、そのキーが手元にあるときだけサインインできます。", "Le secret reste sur la clé de sécurité : ce fichier ne fait que la désigner, et ne connecte qu’avec cette clé sous la main.", "Das Geheimnis bleibt auf dem Sicherheitsschlüssel: Diese Datei verweist nur darauf und meldet nur mit diesem Schlüssel zur Hand an."],
    "key.export.chmod": ["On a computer, ssh uses a key file only if no one else can read it: run chmod 600 on it on Linux and macOS.", "放到电脑上以后，只有别人读不了这个文件，ssh 才会用它：在 Linux 和 macOS 上对它运行 chmod 600。", "コンピュータの ssh は、ほかの人が読めない鍵ファイルしか使いません。Linux と macOS ではファイルに chmod 600 を実行してください。", "Sur un ordinateur, ssh n’utilise un fichier de clé que si personne d’autre ne peut le lire : lancez chmod 600 dessus sous Linux et macOS.", "Auf einem Computer nutzt ssh eine Schlüsseldatei nur, wenn niemand sonst sie lesen kann: Unter Linux und macOS chmod 600 darauf ausführen."],
    "key.export.save": ["Save…", "保存…", "保存…", "Enregistrer…", "Sichern…"],
    "key.export.failed": ["Export failed", "导出失败", "書き出しに失敗しました", "Échec de l’export", "Export fehlgeschlagen"],
    "key.export.unreadable": ["This key can’t be read, so it can’t be exported.", "这把密钥读不出来，没法导出。", "この鍵を読み取れないため、書き出せません。", "Cette clé est illisible, elle ne peut donc pas être exportée.", "Dieser Schlüssel ist nicht lesbar und kann daher nicht exportiert werden."],
    "key.export.unwritten": ["The file could not be written.", "文件没能写入。", "ファイルを書き込めませんでした。", "Le fichier n’a pas pu être écrit.", "Die Datei konnte nicht geschrieben werden."],
    "key.export.nopicker": ["There is no app on this phone to save the file with.", "这台手机上没有能保存文件的应用。", "このスマートフォンにはファイルを保存できるアプリがありません。", "Aucune app de ce téléphone ne peut enregistrer le fichier.", "Auf diesem Telefon gibt es keine App, mit der sich die Datei sichern lässt."],
    "f.remotecmd": ["Remote command", "远程命令", "リモートコマンド", "Commande distante", "Remote-Befehl"],
    "f.remotecmd.foot": [
        "Blank runs `thinkterm cli --prefer-mux proxy` on the host.",
        "留空就在主机上跑 `thinkterm cli --prefer-mux proxy`。",
        "空欄ならホストで `thinkterm cli --prefer-mux proxy` を実行します。",
        "Vide, la commande `thinkterm cli --prefer-mux proxy` est lancée sur l’hôte.",
        "Leer führt auf dem Host `thinkterm cli --prefer-mux proxy` aus.",
    ],
    "f.hostkey": ["Host key", "主机密钥", "ホスト鍵", "Clé de l’hôte", "Hostschlüssel"],
    "hostkey.approve.title": [
        "Trust this SSH host key?",
        "信任这个 SSH 主机密钥？",
        "この SSH ホスト鍵を信頼しますか？",
        "Faire confiance à cette clé d’hôte SSH ?",
        "Diesem SSH-Hostschlüssel vertrauen?",
    ],
    "hostkey.approve.body": [
        "Before sending a password or authenticating with a key, verify this SHA-256 fingerprint with the server administrator over a trusted channel. Cancel if it differs.",
        "发送密码或进行密钥认证前，请通过可信渠道与服务器管理员核对以上 SHA-256 指纹。不一致请取消。",
        "パスワードを送信したり鍵で認証したりする前に、信頼できる通信手段でサーバー管理者にこの SHA-256 フィンガープリントを確認してください。一致しない場合はキャンセルしてください。",
        "Avant d’envoyer un mot de passe ou de vous authentifier avec une clé, vérifiez cette empreinte SHA-256 auprès de l’administrateur du serveur via un canal de confiance. Annulez si elle ne correspond pas.",
        "Bevor Sie ein Passwort senden oder sich mit einem Schlüssel authentifizieren, gleichen Sie diesen SHA-256-Fingerabdruck über einen vertrauenswürdigen Kanal mit dem Serveradministrator ab. Brechen Sie bei einer Abweichung ab.",
    ],
    "hostkey.approve.accept": [
        "Trust and connect",
        "信任并连接",
        "信頼して接続",
        "Faire confiance et se connecter",
        "Vertrauen und verbinden",
    ],
    # settings
    "cursor.auto": [
        "As the program sets",
        "跟随程序",
        "プログラムに従う",
        "Comme le programme",
        "Wie vom Programm gesetzt",
    ],
    "k.keybar.foot": [
        "The keys under the terminal. More of them live in the key panel, on the button at the bar's right end.",
        "终端下面那排键。更多按键在按键面板里，点按键条右端的按钮打开。",
        "ターミナル下のキーです。残りはキーバー右端のボタンで開くキーパネルにあります。",
        "Les touches sous le terminal. Les autres sont dans le panneau, ouvert par le bouton à droite de la barre.",
        "Die Tasten unter dem Terminal. Weitere liegen im Tastenfeld, über die Taste am rechten Ende der Leiste.",
    ],
    "theme.search": [
        "Search schemes",
        "搜索配色",
        "配色を検索",
        "Rechercher un thème",
        "Farbschemas durchsuchen",
    ],
    # tree and overview
    "otherwindows": ["Other windows", "其他窗口", "ほかのウインドウ", "Autres fenêtres", "Andere Fenster"],
    "window.n": ["Window %d", "窗口 %d", "ウインドウ %d", "Fenêtre %d", "Fenster %d"],
    "tab.one": ["%d tab", "%d 个标签", "タブ %d", "%d onglet", "%d Tab"],
    "tab.n": ["%d tabs", "%d 个标签", "タブ %d", "%d onglets", "%d Tabs"],
    "panes.n": ["%d panes", "%d 个窗格", "ペイン %d", "%d volets", "%d Bereiche"],
    "thread.off": ["off", "已关", "停止中", "arrêté", "aus"],
    "tab.num": ["Tab %d", "标签 %d", "タブ %d", "Onglet %d", "Tab %d"],
    "overview.none": [
        "No threads on this server.",
        "这台服务器上没有会话。",
        "このサーバーにスレッドはありません。",
        "Aucun fil sur ce serveur.",
        "Keine Threads auf diesem Server.",
    ],
    # terminal screen
    "m.threadstabs": ["Threads and tabs…", "会话与标签…", "スレッドとタブ…", "Fils et onglets…", "Threads & Tabs…"],
    "m.overview": ["Overview…", "总览…", "概要…", "Vue d’ensemble…", "Übersicht…"],
    "m.settings": ["Settings…", "设置…", "設定…", "Réglages…", "Einstellungen…"],
    "pane.title": ["Pane", "窗格", "ペイン", "Volet", "Bereich"],
    "tab.title": ["Tab", "标签", "タブ", "Onglet", "Tab"],
    "card.connecting": [
        "Connecting to %@",
        "正在连接 %@",
        "%@ に接続中",
        "Connexion à %@",
        "Verbinde mit %@",
    ],
    "card.attaching": [
        "Starting ThinkTerm on %@",
        "正在 %@ 上启动 ThinkTerm",
        "%@ で ThinkTerm を起動中",
        "Démarrage de ThinkTerm sur %@",
        "ThinkTerm wird auf %@ gestartet",
    ],
    "card.reconnecting": [
        "Reconnecting to %@…",
        "正在重连 %@…",
        "%@ に再接続中…",
        "Reconnexion à %@…",
        "Neu verbinden mit %@…",
    ],
    "card.failed": [
        "Couldn’t connect to %@",
        "无法连接 %@",
        "%@ に接続できません",
        "Connexion impossible à %@",
        "Keine Verbindung zu %@",
    ],
    "forgetretry": [
        "Forget key & retry",
        "忘记密钥并重试",
        "鍵を忘れて再試行",
        "Oublier la clé et réessayer",
        "Schlüssel vergessen & erneut",
    ],
    "hint.auth": [
        "The host did not accept the user name with this key or password.",
        "主机不接受这个用户名配这把密钥或这个密码。",
        "ホストがこのユーザ名と鍵（またはパスワード）を受け付けませんでした。",
        "L’hôte n’a pas accepté ce nom d’utilisateur avec cette clé ou ce mot de passe.",
        "Der Host hat den Benutzernamen mit diesem Schlüssel oder Passwort nicht akzeptiert.",
    ],
    "hint.keychanged": [
        "The host's key is not the one seen before. If the host was reinstalled, forget the old key.",
        "主机密钥和上次见到的不一样。如果主机重装过，就忘掉旧密钥。",
        "ホスト鍵が以前と違います。ホストを入れ直したなら、古い鍵を忘れてください。",
        "La clé de l’hôte n’est pas celle vue précédemment. Si l’hôte a été réinstallé, oubliez l’ancienne clé.",
        "Der Hostschlüssel ist nicht der bekannte. Wurde der Host neu installiert, vergessen Sie den alten Schlüssel.",
    ],
    "hint.unreachable": [
        "The host did not answer on this address and port. Check the network, or a VPN such as Tailscale.",
        "主机在这个地址和端口上没有应答。检查网络，或者 Tailscale 这类 VPN。",
        "このアドレスとポートでホストが応答しません。ネットワークや Tailscale などの VPN を確認してください。",
        "L’hôte n’a pas répondu à cette adresse et ce port. Vérifiez le réseau, ou un VPN tel que Tailscale.",
        "Der Host antwortet nicht auf dieser Adresse und diesem Port. Prüfen Sie das Netzwerk oder ein VPN wie Tailscale.",
    ],
    "hint.notfound": [
        "ThinkTerm is not installed on the host, or not on its PATH.",
        "主机上没装 ThinkTerm，或者它不在 PATH 里。",
        "ホストに ThinkTerm が入っていないか、PATH にありません。",
        "ThinkTerm n’est pas installé sur l’hôte, ou n’est pas dans son PATH.",
        "ThinkTerm ist auf dem Host nicht installiert oder nicht im PATH.",
    ],
    "hint.version": [
        "The host runs another version of ThinkTerm. Update one of the two.",
        "主机上的 ThinkTerm 是另一个版本。升级其中一边。",
        "ホストの ThinkTerm はバージョンが違います。どちらかを更新してください。",
        "L’hôte utilise une autre version de ThinkTerm. Mettez l’un des deux à jour.",
        "Auf dem Host läuft eine andere ThinkTerm-Version. Aktualisieren Sie eine von beiden.",
    ],
    # files left on the host from the phone
    "attach": ["Attach", "添加附件", "添付", "Joindre", "Anhängen"],
    "attach.photo": ["Photo Library", "照片图库", "写真ライブラリ", "Photothèque", "Fotomediathek"],
    "attach.file": ["Choose File", "选取文件", "ファイルを選択", "Choisir un fichier", "Datei auswählen"],
    "attach.paste": ["Paste Image", "粘贴图片", "画像をペースト", "Coller l’image", "Bild einsetzen"],
    "upload.unread": ["Could not read %@", "无法读取 %@", "%@ を読み込めません", "Impossible de lire %@", "%@ kann nicht gelesen werden"],
    # the app's own device in a tailnet
    "tn.join": ["Join a Tailnet", "加入 Tailnet", "Tailnet に参加", "Rejoindre un tailnet", "Einem Tailnet beitreten"],
    "tn.join.foot": ["ThinkTerm joins as a device of its own: the Tailscale app is not needed. Experimental.", "ThinkTerm 以独立设备加入，不需要另装 Tailscale。实验功能。", "ThinkTerm は独立したデバイスとして参加します。Tailscale アプリは不要です。試験的な機能です。", "ThinkTerm rejoint le tailnet comme un appareil à part : l’app Tailscale n’est pas nécessaire. Expérimental.", "ThinkTerm tritt als eigenes Gerät bei: Die Tailscale-App wird nicht benötigt. Experimentell."],
    "tn.off": ["Off", "未开启", "オフ", "Désactivé", "Aus"],
    "tn.starting": ["Connecting…", "正在连接…", "接続中…", "Connexion…", "Verbinden …"],
    "tn.needslogin": ["Needs login", "需要登录", "ログインが必要", "Connexion requise", "Anmeldung erforderlich"],
    "tn.connected": ["Connected as %@", "已连接：%@", "%@ として接続済み", "Connecté en tant que %@", "Verbunden als %@"],
    "tn.failed": ["Not connected", "未连上", "未接続", "Non connecté", "Nicht verbunden"],
    "tn.login": ["Log In…", "登录…", "ログイン…", "Se connecter…", "Anmelden …"],
    "tn.copylink": ["Copy Login Link", "复制登录链接", "ログインリンクをコピー", "Copier le lien de connexion", "Anmeldelink kopieren"],
    # The first run's pages (ThinkTerm's own tagline, from the READMEs).
    "ob.tagline": ["Your machines fuse into one.", "让你的多台机器融为一体。", "複数のマシンを、ひとつの作業環境に。", "Vos machines réunies dans un même espace de travail.", "Deine Rechner werden zu einer gemeinsamen Arbeitsumgebung."],
    "ob.continue": ["Continue", "继续", "続ける", "Continuer", "Weiter"],
    "ob.connect": ["Connect a Computer", "连接电脑", "コンピュータに接続", "Connecter un ordinateur", "Computer verbinden"],
    "ob.connect.body": ["The computer needs ThinkTerm installed.", "电脑上需要装有 ThinkTerm。", "コンピュータに ThinkTerm がインストールされている必要があります。", "ThinkTerm doit être installé sur l’ordinateur.", "Auf dem Computer muss ThinkTerm installiert sein."],
    "ob.tailscale": ["Sign In with Tailscale", "通过 Tailscale 登录", "Tailscale でログイン", "Se connecter avec Tailscale", "Mit Tailscale anmelden"],
    "ob.manual": ["Add Manually", "手动添加", "手動で追加", "Ajouter manuellement", "Manuell hinzufügen"],
    "ob.later": ["Later", "稍后", "あとで", "Plus tard", "Später"],
    "ob.welcome": ["Welcome", "欢迎", "ようこそ", "Bienvenue", "Willkommen"],
    "ob.start": ["Get Started", "开始使用", "はじめる", "Commencer", "Los geht’s"],
    "ob.show": ["Show Welcome", "显示欢迎页", "ようこそ画面を表示", "Afficher l’introduction", "Begrüßung anzeigen"],
    "f.icon": ["Icon", "图标", "アイコン", "Icône", "Symbol"],
    "host.open": ["Open", "打开", "開く", "Ouvrir", "Öffnen"],
    "host.connected": ["Connected", "已连接", "接続済み", "Connecté", "Verbunden"],
    "host.notconnected": ["Not Connected", "未连接", "未接続", "Non connecté", "Nicht verbunden"],
    "host.duplicate": ["Duplicate Host", "复制这台主机", "ホストを複製", "Dupliquer l’hôte", "Host duplizieren"],
    "host.delete": ["Delete Host", "删除主机", "ホストを削除", "Supprimer l’hôte", "Host löschen"],
    "about.versionline": ["Version %@", "版本 %@", "バージョン %@", "Version %@", "Version %@"],
    "about.copy": ["Copy Info", "复制信息", "情報をコピー", "Copier les infos", "Infos kopieren"],
    "about.build": ["Build", "构建", "ビルド", "Compilation", "Build"],
    "about.platform": ["Platform", "平台", "プラットフォーム", "Plateforme", "Plattform"],
    "about.license": ["License", "许可证", "ライセンス", "Licence", "Lizenz"],
    "about.source": ["Source Code", "源代码", "ソースコード", "Code source", "Quellcode"],
    "about.releasenotes": ["Release Notes", "发布说明", "リリースノート", "Notes de version", "Release-Notes"],
    "about.notices": ["Notices", "第三方声明", "表記", "Mentions", "Hinweise"],
    "about.privacy": ["Privacy", "隐私", "プライバシー", "Confidentialité", "Datenschutz"],
    "tn.added": ["Added", "已添加", "追加済み", "Ajouté", "Hinzugefügt"],
    "tn.signin": ["Sign In to Tailscale", "登录 Tailscale", "Tailscale にログイン", "Se connecter à Tailscale", "Bei Tailscale anmelden"],
    "tn.login.body": ["Sign in to Tailscale in the browser; it connects by itself once you have.", "在浏览器里登录 Tailscale，登录后自动连上。", "ブラウザで Tailscale にログインすると、自動で接続します。", "Connectez-vous à Tailscale dans le navigateur ; la connexion se fait d’elle-même ensuite.", "Melde dich im Browser bei Tailscale an; danach verbindet es sich von selbst."],
    "tn.connected.body": ["This device is in your tailnet; its other machines are on the Hosts page.", "这台设备在你的 tailnet 里，主机页能看到其他机器。", "この端末は tailnet に参加しています。ほかのマシンはホストのページにあります。", "Cet appareil est dans votre tailnet ; ses autres machines sont sur la page Hôtes.", "Dieses Gerät ist in deinem Tailnet; die anderen Geräte findest du unter Hosts."],
    "tn.qr.title": ["Sign In on Another Device", "用另一台设备登录", "別の端末でログイン", "Se connecter sur un autre appareil", "Auf einem anderen Gerät anmelden"],
    "tn.thisdevice": ["This Device", "这台设备", "この端末", "Cet appareil", "Dieses Gerät"],
    "tn.address": ["Address", "地址", "アドレス", "Adresse", "Adresse"],
    "tn.machines": ["Other Machines", "其他机器", "ほかのマシン", "Autres machines", "Andere Geräte"],
    "tn.online.count": ["%@ online", "%@ 台在线", "%@ 台オンライン", "%@ en ligne", "%@ online"],
    "tn.turnoff": ["Turn Off for Now", "暂时关闭", "一時的にオフ", "Désactiver pour l’instant", "Vorerst ausschalten"],
    "tn.turnoff.foot": ["Turning off keeps the sign-in: on again, it connects at once. Logging out needs a new sign-in.", "暂时关闭会保留登录，下次打开直接连上；退出登录后要重新登录。", "オフにしてもログインは残り、次にオンにするとすぐ接続します。ログアウトすると再ログインが必要です。", "Désactiver garde la connexion au compte : réactivé, il se connecte aussitôt. Se déconnecter demande de se reconnecter.", "Ausschalten behält die Anmeldung: wieder eingeschaltet, verbindet es sich sofort. Nach dem Abmelden musst du dich neu anmelden."],
    # Settings, About: what the app ships that is not its own (Licenses.swift).
    "licenses": ["Open Source Licenses", "开源许可", "オープンソースライセンス", "Licences open source", "Open-Source-Lizenzen"],
    "licenses.assets": ["Fonts and Icons", "字体和图标", "フォントとアイコン", "Polices et icônes", "Schriften und Symbole"],
    "licenses.rust": ["Rust Libraries", "Rust 库", "Rust ライブラリ", "Bibliothèques Rust", "Rust-Bibliotheken"],
    "licenses.android": ["Android Libraries", "Android 库", "Android ライブラリ", "Bibliothèques Android", "Android-Bibliotheken"],
    "licenses.includes": ["Includes %@", "包含 %@", "含まれるもの: %@", "Comprend %@", "Enthält %@"],
    "licenses.search": ["Search Licenses", "搜索许可", "ライセンスを検索", "Rechercher une licence", "Lizenzen durchsuchen"],
    "tn.qr": ["Or scan this with another device's camera and log in there.", "也可以用另一台设备的相机扫这个码，在那台设备上登录。", "または別のデバイスのカメラでこのコードを読み取り、そちらでログインします。", "Ou scannez ce code avec l’appareil photo d’un autre appareil et connectez-vous sur celui-ci.", "Oder scannen Sie diesen Code mit der Kamera eines anderen Geräts und melden Sie sich dort an."],
    "tn.authkey": ["Auth Key", "认证密钥", "認証キー", "Clé d’authentification", "Auth-Schlüssel"],
    "tn.control": ["Control Server", "控制服务器", "コントロールサーバー", "Serveur de contrôle", "Kontrollserver"],
    "tn.name": ["Device Name", "设备名称", "デバイス名", "Nom de l’appareil", "Gerätename"],
    "tn.auto": ["Automatic", "自动", "自動", "Automatique", "Automatisch"],
    "tn.logout": ["Log Out", "退出登录", "ログアウト", "Se déconnecter", "Abmelden"],
    "tn.online": ["Online", "在线", "オンライン", "En ligne", "Online"],
    "tn.offline": ["Offline", "离线", "オフライン", "Hors ligne", "Offline"],
    "tn.none": ["No other machines in this tailnet.", "这个 tailnet 里没有其他机器。", "この tailnet に他のマシンはありません。", "Aucune autre machine dans ce tailnet.", "Keine weiteren Geräte in diesem Tailnet."],
    "tn.needsapproval": ["Waiting for approval", "等待批准", "承認待ち", "En attente d’approbation", "Wartet auf Genehmigung"],
    "tn.approval.hint": ["This device is signed in and waits for an admin to approve it in the tailnet’s admin console. It connects by itself within a minute or two of being approved. If it joined with an auth key, check that the key is still valid.", "这台设备已登录，正在等管理员在 tailnet 管理后台批准。批准后一两分钟内会自动连上。如果是用认证密钥加入的，请确认密钥仍然有效。", "このデバイスはサインイン済みで、tailnet の管理コンソールで管理者が承認するのを待っています。承認されると 1～2 分以内に自動で接続します。認証キーで参加した場合は、キーが有効か確認してください。", "Cet appareil est connecté et attend qu’un administrateur l’approuve dans la console d’administration du tailnet. Il se connecte de lui-même une à deux minutes après l’approbation. S’il a rejoint le tailnet avec une clé d’authentification, vérifiez qu’elle est toujours valide.", "Dieses Gerät ist angemeldet und wartet darauf, dass ein Admin es in der Admin-Konsole des Tailnets genehmigt. Nach der Genehmigung verbindet es sich innerhalb von ein bis zwei Minuten von selbst. Wurde es mit einem Auth-Schlüssel hinzugefügt, prüfen Sie, ob der Schlüssel noch gültig ist."],
    # the right sidebar
    "panel.right": ["Right Sidebar", "右侧栏", "右サイドバー", "Barre latérale droite", "Rechte Seitenleiste"],
    "panel.agents": ["Agents", "Agents", "エージェント", "Agents", "Agenten"],
    # Under an agent's open sub-tasks: how many more there are than it
    # lists, as the desktop's right-agents-more-subtasks says it.
    "agents.more": ["%d more", "还有 %d 个", "ほか %d 件", "%d de plus", "%d weitere"],
    # how the sidebar shows the Spaces
    "i.spaces": ["Spaces in the Sidebar", "侧栏里的 Space", "サイドバーの Space", "Spaces dans la barre latérale", "Spaces in der Seitenleiste"],
    "i.spaces.list": ["List", "列表", "リスト", "Liste", "Liste"],
    "i.spaces.menu": ["Menu", "下拉菜单", "メニュー", "Menu", "Menü"],
    # the panes of a tab, one at a time
    "panes.title": ["Panes", "窗格", "ペイン", "Volets", "Bereiche"],
    "pane.split.right": ["Split Right", "右边新开", "右に分割", "Diviser à droite", "Rechts teilen"],
    "pane.split.below": ["Split Below", "下面新开", "下に分割", "Diviser en bas", "Unten teilen"],
    "pane.close": ["Close Pane", "关闭窗格", "ペインを閉じる", "Fermer le volet", "Bereich schließen"],
    "keyboard.show": ["Show Keyboard", "显示键盘", "キーボードを表示", "Afficher le clavier", "Tastatur einblenden"],
    "keyboard.hide": ["Hide Keyboard", "收起键盘", "キーボードを隠す", "Masquer le clavier", "Tastatur ausblenden"],
    # key bar and panel
    "k.function": ["Function", "功能键", "ファンクション", "Fonction", "Funktion"],
    "k.navigation": ["Navigation", "导航", "ナビゲーション", "Navigation", "Navigation"],
    "k.symbols": ["Symbols", "符号", "記号", "Symboles", "Zeichen"],
    "k.control": ["Control", "控制键", "コントロール", "Contrôle", "Steuerung"],
    "p.panel": ["Panel", "面板", "パネル", "Panneau", "Panel"],
    "snip.new": ["New snippet", "新建片段", "新しいスニペット", "Nouvel extrait", "Neuer Schnipsel"],
    "snip.title": ["Snippet", "片段", "スニペット", "Extrait", "Schnipsel"],
    "snip.command": ["Command", "命令", "コマンド", "Commande", "Befehl"],
    "snip.enter": [
        "Press Enter after sending",
        "发送后按回车",
        "送信後に Enter を押す",
        "Appuyer sur Entrée après l’envoi",
        "Nach dem Senden Enter drücken",
    ],
    "hist.empty": [
        "Nothing sent from here yet",
        "还没有从这里发送过内容",
        "ここから送ったものはまだありません",
        "Rien n’a encore été envoyé d’ici",
        "Von hier wurde noch nichts gesendet",
    ],
    # jump hosts: a host reached through another saved one
    "f.jump": ["Jump host", "跳板机", "踏み台ホスト", "Hôte de rebond", "Sprunghost"],
    "f.jump.none": ["None", "无", "なし", "Aucun", "Keiner"],
    "f.jump.foot": [
        "Reach this host through another saved host, as ssh -J does. Each signs in with its own login, and its key is checked on its own.",
        "经另一台已保存的主机连到这台，和 ssh -J 一样。两台各用自己的登录方式，指纹也各自确认。",
        "ssh -J と同じように、保存済みの別のホストを経由してこのホストに接続します。それぞれ自分のログイン情報でサインインし、鍵もそれぞれ確認します。",
        "Atteindre cet hôte via un autre hôte enregistré, comme ssh -J. Chacun se connecte avec ses propres identifiants et sa clé est vérifiée à part.",
        "Diesen Host über einen anderen gespeicherten Host erreichen, wie mit ssh -J. Jeder meldet sich mit seinen eigenen Zugangsdaten an, und sein Schlüssel wird für sich geprüft.",
    ],
    "f.jump.isjump": [
        "Other hosts are reached through this one, so it can't have a jump host of its own.",
        "有别的主机经它连接，所以它自己不能再设跳板机。",
        "他のホストがこのホストを経由しているため、このホスト自体には踏み台を設定できません。",
        "D'autres hôtes passent par celui-ci : il ne peut pas avoir son propre hôte de rebond.",
        "Andere Hosts werden über diesen erreicht, daher kann er selbst keinen Sprunghost haben.",
    ],
    "jump.via": ["via %@", "经由 %@", "%@ 経由", "via %@", "über %@"],
    "jump.inuse.title": [
        "This host is a jump host",
        "这台主机正被当作跳板机",
        "このホストは踏み台として使われています",
        "Cet hôte sert d'hôte de rebond",
        "Dieser Host ist ein Sprunghost",
    ],
    "jump.inuse.body": [
        "%@ is reached through it. Change that host's jump host first, then delete this one.",
        "%@ 经它连接。先把那台的跳板机改掉，再删这台。",
        "%@ がこのホストを経由しています。先にそのホストの踏み台を変更してから削除してください。",
        "%@ passe par lui. Changez d'abord l'hôte de rebond de cet hôte, puis supprimez celui-ci.",
        "%@ wird über ihn erreicht. Ändern Sie zuerst den Sprunghost dieses Hosts und löschen Sie dann diesen.",
    ],
    "jump.missing": [
        "the jump host this host is reached through is no longer saved",
        "这台主机设的跳板机已经不在了",
        "このホストが経由する踏み台ホストはもう保存されていません",
        "l'hôte de rebond par lequel passe cet hôte n'est plus enregistré",
        "der Sprunghost, über den dieser Host erreicht wird, ist nicht mehr gespeichert",
    ],
    "hostkey.approve.jumptitle": [
        "Trust the jump host's key?",
        "信任跳板机的主机密钥？",
        "踏み台ホストの鍵を信頼しますか？",
        "Faire confiance à la clé de l'hôte de rebond ?",
        "Dem Schlüssel des Sprunghosts vertrauen?",
    ],
    "hostkey.approve.jumpwho": [
        "This is the key of %@, the jump host on the way.",
        "这是路上经过的跳板机 %@ 的密钥。",
        "これは経由する踏み台ホスト %@ の鍵です。",
        "C'est la clé de %@, l'hôte de rebond sur le chemin.",
        "Dies ist der Schlüssel von %@, dem Sprunghost auf dem Weg.",
    ],
    # Android's notification while it keeps connections up in the background
    "conn.notify.channel": ["Connections", "连接", "接続", "Connexions", "Verbindungen"],
    "conn.notify.title": [
        "Keeping connections open",
        "正在保持连接",
        "接続を維持しています",
        "Maintien des connexions",
        "Verbindungen bleiben offen",
    ],
    # The app lock (ios/AppLockKit, android/applock) and its Settings page
    "sec.security": ["Security", "安全", "セキュリティ", "Sécurité", "Sicherheit"],
    "lock.app": ["Lock ThinkTerm", "锁定 ThinkTerm", "ThinkTerm をロック", "Verrouiller ThinkTerm", "ThinkTerm sperren"],
    "lock.after": ["Lock After", "离开多久后锁定", "ロックまでの時間", "Verrouiller après", "Sperren nach"],
    "lock.after.60": ["1 minute", "1 分钟", "1 分", "1 minute", "1 Minute"],
    "lock.after.300": ["5 minutes", "5 分钟", "5 分", "5 minutes", "5 Minuten"],
    "lock.after.600": ["10 minutes", "10 分钟", "10 分", "10 minutes", "10 Minuten"],
    "lock.after.1200": ["20 minutes", "20 分钟", "20 分", "20 minutes", "20 Minuten"],
    "lock.after.3600": ["1 hour", "1 小时", "1 時間", "1 heure", "1 Stunde"],
    "lock.note.ios": [
        "Opening ThinkTerm asks for Face ID, Touch ID or your passcode. Back within the time set, it does not ask again.",
        "打开 ThinkTerm 时需要面容 ID、触控 ID 或密码。离开不超过设定的时间，回来不用再验证。",
        "ThinkTerm を開くと Face ID、Touch ID、またはパスコードを求めます。設定した時間内に戻れば、もう一度は求めません。",
        "À l’ouverture, ThinkTerm demande Face ID, Touch ID ou votre code. De retour dans le délai choisi, il ne redemande pas.",
        "Beim Öffnen fragt ThinkTerm nach Face ID, Touch ID oder Ihrem Code. Zurück innerhalb der eingestellten Zeit, fragt es nicht erneut.",
    ],
    "lock.note.android": [
        "Opening ThinkTerm asks for your fingerprint, face or screen lock. Back within the time set, it does not ask again.",
        "打开 ThinkTerm 时需要指纹、人脸或屏幕锁。离开不超过设定的时间，回来不用再验证。",
        "ThinkTerm を開くと指紋、顔、または画面ロックを求めます。設定した時間内に戻れば、もう一度は求めません。",
        "À l’ouverture, ThinkTerm demande votre empreinte, votre visage ou le verrouillage de l’écran. De retour dans le délai choisi, il ne redemande pas.",
        "Beim Öffnen fragt ThinkTerm nach Fingerabdruck, Gesicht oder Displaysperre. Zurück innerhalb der eingestellten Zeit, fragt es nicht erneut.",
    ],
    "lock.nopasscode.ios": [
        "Set a passcode in the Settings app first.",
        "请先在“设置”App 里设置密码。",
        "先に設定アプリでパスコードを設定してください。",
        "Définissez d’abord un code dans l’app Réglages.",
        "Legen Sie zuerst in der Einstellungen-App einen Code fest.",
    ],
    "lock.nopasscode.android": [
        "Set a screen lock in the phone’s Settings first.",
        "请先在手机的设置里设置屏幕锁。",
        "先にスマートフォンの設定で画面ロックを設定してください。",
        "Définissez d’abord un verrouillage de l’écran dans les paramètres du téléphone.",
        "Richten Sie zuerst in den Einstellungen des Telefons eine Displaysperre ein.",
    ],
    "lock.locked": ["ThinkTerm is locked", "ThinkTerm 已锁定", "ThinkTerm はロックされています", "ThinkTerm est verrouillé", "ThinkTerm ist gesperrt"],
    "lock.unlock": ["Unlock", "解锁", "ロック解除", "Déverrouiller", "Entsperren"],
    "lock.reason": ["Unlock ThinkTerm", "解锁 ThinkTerm", "ThinkTerm のロックを解除", "Déverrouiller ThinkTerm", "ThinkTerm entsperren"],
    "lock.reason.on": [
        "Confirm it’s you to turn on the lock",
        "验证身份以开启锁定",
        "本人確認してロックをオンにします",
        "Confirmez votre identité pour activer le verrouillage",
        "Bestätigen Sie Ihre Identität, um die Sperre einzuschalten",
    ],
    "lock.reason.off": [
        "Confirm it’s you to turn off the lock",
        "验证身份以关闭锁定",
        "本人確認してロックをオフにします",
        "Confirmez votre identité pour désactiver le verrouillage",
        "Bestätigen Sie Ihre Identität, um die Sperre auszuschalten",
    ],
    # A hardware keyboard's left Option (Settings > Keyboard)
    "k.optionalt": ["Left Option as Alt", "左 Option 键作 Alt", "左 Option キーを Alt として使う", "Option gauche comme Alt", "Linke Wahltaste als Alt"],
    "k.optionalt.note": [
        "For a hardware keyboard: the left Option key sends Alt, as terminals use it (Alt+B goes back a word); the right one types the keyboard’s own characters. Off, both type them, as some layouts need for @ or [.",
        "外接键盘用：左 Option 键当 Alt 发送，终端里常用（比如 Alt+B 后退一个词）；右 Option 照常打出键盘上的字符。关掉后两边都打字符，有些键盘布局要靠它打 @ 或 [。",
        "ハードウェアキーボード用：左の Option キーを Alt として送ります（Alt+B で 1 語戻るなど）。右の Option はキーボードの文字を入力します。オフにすると両方とも文字を入力します（配列によっては @ や [ に必要です）。",
        "Pour un clavier physique : la touche Option de gauche envoie Alt, comme dans un terminal (Alt+B recule d’un mot) ; celle de droite tape les caractères du clavier. Désactivé, les deux les tapent, comme @ ou [ sur certaines dispositions.",
        "Für eine Hardwaretastatur: Die linke Wahltaste sendet Alt, wie im Terminal üblich (Alt+B springt ein Wort zurück); die rechte tippt die Zeichen der Tastatur. Aus, tippen beide sie, wie manche Layouts es für @ oder [ brauchen.",
    ],
    # A security key (a YubiKey and its kind): the sheet that asks for it,
    # its touch and its PIN, and making a key on it from the host form
    "sk.insert.title": ["Use your security key", "用安全钥匙", "セキュリティキーを使う", "Utilisez votre clé de sécurité", "Sicherheitsschlüssel verwenden"],
    "sk.insert.detail": ["Hold it to the back of the phone, or plug it in", "贴到手机背面，或者插上", "スマートフォンの背面にかざすか、挿してください", "Approchez-la du dos du téléphone, ou branchez-la", "An die Rückseite des Telefons halten oder einstecken"],
    "sk.touch.title": ["Touch your security key", "触摸安全钥匙", "セキュリティキーに触れてください", "Touchez votre clé de sécurité", "Sicherheitsschlüssel berühren"],
    "sk.touch.usb": ["Touch its metal contact when it blinks", "钥匙在闪，摸一下它的金属片", "点滅したら金属部分に触れてください", "Touchez son contact métallique quand elle clignote", "Berühre den Metallkontakt, wenn er blinkt"],
    "sk.touch.nfc": ["Keep it on the phone", "别移开，贴着手机", "スマートフォンにかざしたままにしてください", "Gardez-la contre le téléphone", "Am Telefon halten"],
    "sk.pin.title": ["Security key PIN", "安全钥匙 PIN", "セキュリティキーの PIN", "Code PIN de la clé de sécurité", "PIN des Sicherheitsschlüssels"],
    "sk.pin.retries": ["%@ tries left", "还能试 %@ 次", "あと %@ 回試せます", "%@ essais restants", "Noch %@ Versuche"],
    "sk.pin.wrong": ["Wrong PIN: %@ tries left", "PIN 不对，还能试 %@ 次", "PIN が違います。あと %@ 回試せます", "Code PIN incorrect : %@ essais restants", "Falsche PIN: noch %@ Versuche"],
    "sk.pin.detail": ["The key needs its PIN", "这把钥匙要 PIN", "キーの PIN が必要です", "La clé demande son code PIN", "Der Schlüssel braucht seine PIN"],
    "sk.for.host": ["Signing in to %@", "登录 %@", "%@ にログイン", "Connexion à %@", "Anmeldung bei %@"],
    "sk.create.for": ["New SSH key", "生成新的 SSH 密钥", "新しい SSH 鍵", "Nouvelle clé SSH", "Neuer SSH-Schlüssel"],
    "sk.cancel": ["Cancel", "取消", "キャンセル", "Annuler", "Abbrechen"],
    "sk.ok": ["OK", "确定", "OK", "OK", "OK"],
    "sk.done": ["Done", "完成", "完了", "Terminé", "Fertig"],
    "sk.failed.title": ["The security key didn't work", "安全钥匙没能用上", "セキュリティキーを使えませんでした", "La clé de sécurité n’a pas fonctionné", "Der Sicherheitsschlüssel hat nicht funktioniert"],
    "sk.error.wrong_key": ["This isn't the security key that made this SSH key", "这不是生成这个密钥的那把安全钥匙", "この SSH 鍵を作ったセキュリティキーではありません", "Ce n’est pas la clé de sécurité qui a créé cette clé SSH", "Das ist nicht der Sicherheitsschlüssel, der diesen SSH-Schlüssel erstellt hat"],
    "sk.error.several": ["More than one security key is connected: leave just one", "连着不止一把安全钥匙，只留一把", "セキュリティキーが複数つながっています。1 つだけにしてください", "Plusieurs clés de sécurité sont connectées : n’en gardez qu’une", "Mehrere Sicherheitsschlüssel verbunden: nur einen lassen"],
    "sk.error.u2f_only": ["%@ only speaks the older U2F protocol", "%@ 只支持旧的 U2F 协议", "%@ は古い U2F にしか対応していません", "%@ ne parle que l’ancien protocole U2F", "%@ spricht nur das ältere U2F"],
    "sk.error.pin_not_set": ["This security key has no PIN set yet", "这把安全钥匙还没设置 PIN", "このセキュリティキーにはまだ PIN がありません", "Cette clé de sécurité n’a pas encore de code PIN", "Dieser Sicherheitsschlüssel hat noch keine PIN"],
    "sk.error.pin_blocked": ["The PIN is blocked: too many wrong tries", "PIN 已锁定：错太多次了", "PIN がロックされました", "Le code PIN est bloqué : trop d’essais erronés", "Die PIN ist gesperrt: zu viele Fehlversuche"],
    "sk.error.pin_auth_blocked": ["Too many wrong PINs: take the key away and try again", "PIN 错太多次：把钥匙拿开再试", "PIN を何度も間違えました。キーを離してからやり直してください", "Trop de codes PIN erronés : retirez la clé et réessayez", "Zu viele falsche PINs: Schlüssel entfernen und erneut versuchen"],
    "sk.error.unsupported": ["This security key can't make this kind of key", "这把安全钥匙不能生成这种密钥", "このセキュリティキーではこの種類の鍵を作れません", "Cette clé de sécurité ne peut pas créer ce type de clé", "Dieser Sicherheitsschlüssel kann diese Art Schlüssel nicht erstellen"],
    "key.create.sk": ["New key on a security key", "用安全钥匙生成密钥", "セキュリティキーで鍵を作成", "Nouvelle clé sur une clé de sécurité", "Neuer Schlüssel auf einem Sicherheitsschlüssel"],
    "key.loaded.sk": ["Security key loaded", "已载入安全钥匙密钥", "セキュリティキーの鍵を読み込みました", "Clé de sécurité chargée", "Sicherheitsschlüssel geladen"],
    # Making a key on a security key: what kind; reading the keys one keeps
    "key.load.sk": ["Load keys from a security key", "从安全钥匙读取密钥", "セキュリティキーから鍵を読み込む", "Charger les clés d’une clé de sécurité", "Schlüssel von einem Sicherheitsschlüssel laden"],
    "sk.options.title": ["New key on a security key", "用安全钥匙生成新密钥", "セキュリティキーで新しい鍵を作成", "Nouvelle clé sur une clé de sécurité", "Neuer Schlüssel auf einem Sicherheitsschlüssel"],
    "sk.options.plain": ["Kept on this phone, and a touch to sign in", "密钥存在这台手机上，登录时摸一下钥匙", "鍵はこのスマートフォンに、サインインはタッチで", "Gardée sur ce téléphone, et un toucher pour se connecter", "Auf diesem Telefon gespeichert, zum Anmelden eine Berührung"],
    "sk.options.ed25519": ["Ed25519 needs a newer security key", "Ed25519 需要较新的安全钥匙", "Ed25519 には新しめのセキュリティキーが必要です", "Ed25519 demande une clé de sécurité récente", "Ed25519 braucht einen neueren Sicherheitsschlüssel"],
    "sk.options.verify": ["The key’s PIN at every sign-in, as well as a touch", "每次登录都要输钥匙的 PIN，再摸一下", "サインインのたびにキーの PIN とタッチ", "Le code PIN de la clé à chaque connexion, en plus d’un toucher", "Bei jeder Anmeldung die PIN des Schlüssels und eine Berührung"],
    "sk.options.resident": ["Kept on the key: any device can load it, after the PIN", "存在钥匙里：任何设备输入 PIN 后都能读出来用", "キーに保存：どの端末でも PIN の後に読み込めます", "Gardée sur la clé : tout appareil peut la charger, après le code PIN", "Auf dem Schlüssel: jedes Gerät kann ihn nach der PIN laden"],
    "sk.options.resident_verify": ["Kept on the key, and its PIN at every sign-in", "存在钥匙里，并且每次登录都要 PIN", "キーに保存し、サインインのたびに PIN", "Gardée sur la clé, avec son code PIN à chaque connexion", "Auf dem Schlüssel, und bei jeder Anmeldung seine PIN"],
    "sk.option.ecdsa": ["ECDSA", "ECDSA", "ECDSA", "ECDSA", "ECDSA"],
    "sk.option.ed25519": ["Ed25519", "Ed25519", "Ed25519", "Ed25519", "Ed25519"],
    "sk.option.touch": ["Touch", "摸一下", "タッチ", "Toucher", "Berührung"],
    "sk.option.touch_pin": ["Touch + PIN", "摸一下 + PIN", "タッチ + PIN", "Toucher + PIN", "Berührung + PIN"],
    "sk.option.file": ["This phone", "存在这台手机", "このスマートフォン", "Ce téléphone", "Dieses Telefon"],
    "sk.option.kept": ["On the key", "存在钥匙里", "キーに保存", "Sur la clé", "Auf dem Schlüssel"],
    "sk.continue": ["Continue", "继续", "続ける", "Continuer", "Weiter"],
    "sk.load.for": ["SSH keys kept on the key", "钥匙里存的 SSH 密钥", "キーに保存された SSH 鍵", "Clés SSH gardées sur la clé", "Auf dem Schlüssel gespeicherte SSH-Schlüssel"],
    "sk.load.pin": ["The key needs its PIN to list the keys it keeps", "列出钥匙里存的密钥需要它的 PIN", "保存された鍵を一覧するにはキーの PIN が必要です", "La clé demande son code PIN pour lister les clés qu’elle garde", "Der Schlüssel braucht seine PIN, um seine Schlüssel aufzulisten"],
    "sk.load.pick": ["Pick the key for this host", "选一个用于这台主机的密钥", "このホストで使う鍵を選んでください", "Choisissez la clé de cet hôte", "Wähle den Schlüssel für diesen Host"],
    "sk.error.cannot_protect": ["The security key did not confirm the required credential protection.", "安全钥匙未确认按要求保护此凭据。", "要求した保護レベルをセキュリティキーが確認できませんでした。", "La clé de sécurité n’a pas confirmé le niveau de protection demandé.", "Der Sicherheitsschlüssel hat den geforderten Schutz nicht bestätigt."],
    "sk.error.incomplete_rp": ["The security key returned an incomplete SSH application name. The key could not be recovered.", "安全钥匙返回的 SSH 应用名称不完整，无法恢复该密钥。", "SSH アプリケーション名が不完全なため、鍵を復元できません。", "Le nom d’application SSH renvoyé est incomplet. Impossible de récupérer la clé.", "Der zurückgegebene SSH-Anwendungsname ist unvollständig. Der Schlüssel kann nicht wiederhergestellt werden."],
    "sk.error.enrollment_uncertain": ["The token may have saved the new credential. Load its keys before trying to create another.", "安全钥匙可能已经保存了新凭据。请先加载钥匙中的密钥，再决定是否重新创建。", "新しい認証情報が保存された可能性があります。再作成する前にキーから鍵を読み込んでください。", "La clé de sécurité a peut-être enregistré le nouvel identifiant. Chargez ses clés avant d’en créer un autre.", "Der Sicherheitsschlüssel hat den neuen Zugang möglicherweise gespeichert. Lade zuerst die gespeicherten Schlüssel, bevor du einen weiteren erstellst."],
    "sk.error.cannot_list": ["This security key can’t list the keys kept on it", "这把安全钥匙不能列出它存的密钥", "このセキュリティキーは保存した鍵を一覧できません", "Cette clé de sécurité ne peut pas lister les clés qu’elle garde", "Dieser Sicherheitsschlüssel kann seine gespeicherten Schlüssel nicht auflisten"],
    "sk.error.none_kept": ["This security key keeps no SSH keys", "这把安全钥匙里没有存 SSH 密钥", "このセキュリティキーには SSH 鍵が保存されていません", "Cette clé de sécurité ne garde aucune clé SSH", "Auf diesem Sicherheitsschlüssel sind keine SSH-Schlüssel gespeichert"],
    # The connection page after a sign-in with a security key ended without it
    "hint.sk.cancelled": ["Signing in with the security key was cancelled.", "已取消用安全钥匙登录。", "セキュリティキーでのサインインをキャンセルしました。", "La connexion avec la clé de sécurité a été annulée.", "Die Anmeldung mit dem Sicherheitsschlüssel wurde abgebrochen."],
    "hint.sk.failed": ["Could not sign in with the security key. Hold it to the back of the phone or plug it in, then retry.", "没能用安全钥匙登录。把钥匙贴到手机背面或插上，再重试。", "セキュリティキーでサインインできませんでした。キーをスマートフォンの背面にかざすか差し込んでから、再試行してください。", "Impossible de se connecter avec la clé de sécurité. Approchez-la du dos du téléphone ou branchez-la, puis réessayez.", "Anmeldung mit dem Sicherheitsschlüssel fehlgeschlagen. Halte ihn an die Rückseite des Telefons oder stecke ihn ein und versuche es erneut."],
    # The banner in the app when an agent finishes or stops on an error (`AgentBanners`)
    "agent.banner.finished": ["%@ finished", "%@ 完成了", "%@ が完了しました", "%@ a terminé", "%@ ist fertig"],
    "agent.banner.failed": ["%@ stopped with an error", "%@ 出错停下了", "%@ がエラーで停止しました", "%@ s’est arrêté sur une erreur", "%@ wurde mit einem Fehler beendet"],
    # A connected computer's Server Status page (ServerStatus.swift, ServerStatus.kt)
    "monitor.title": ["Server Status", "服务器状态", "サーバーの状態", "État du serveur", "Serverstatus"],
    "monitor.setting": ["Server Status", "服务器状态", "サーバーの状態", "État du serveur", "Serverstatus"],
    "monitor.setting.foot": ["Adds Server Status to a connected computer’s ⋯ menu and to the terminal’s sidebar. While that page is open, ThinkTerm runs read-only commands on the computer over the same connection every few seconds. Nothing is installed or saved.", "在已连接电脑的 ⋯ 菜单和终端的侧栏里加入“服务器状态”。只有这个页面开着时，ThinkTerm 才会通过同一条连接，每隔几秒在那台电脑上运行只读命令。不安装任何东西，也不保存数据。", "接続中のコンピュータの ⋯ メニューとターミナルのサイドバーに「サーバーの状態」を追加します。このページを開いている間だけ、ThinkTerm は同じ接続を通じて数秒ごとに読み取り専用のコマンドをそのコンピュータで実行します。何もインストールせず、データも保存しません。", "Ajoute État du serveur au menu ⋯ d’un ordinateur connecté et à la barre latérale du terminal. Tant que cette page est ouverte, ThinkTerm exécute toutes les quelques secondes des commandes en lecture seule sur l’ordinateur, par la même connexion. Rien n’est installé ni enregistré.", "Fügt dem ⋯-Menü eines verbundenen Computers und der Seitenleiste des Terminals „Serverstatus“ hinzu. Solange diese Seite offen ist, führt ThinkTerm über dieselbe Verbindung alle paar Sekunden schreibgeschützte Befehle auf dem Computer aus. Es wird nichts installiert oder gespeichert."],
    "monitor.rate": ["%@/s", "%@/s", "%@/s", "%@/s", "%@/s"],
    "monitor.d": ["%dd", "%d天", "%d日", "%d j", "%d T."],
    "monitor.h": ["%dh", "%d小时", "%d時間", "%d h", "%d Std."],
    "monitor.m": ["%dm", "%d分钟", "%d分", "%d min", "%d Min."],
    "monitor.ms": ["%d ms", "%d ms", "%d ms", "%d ms", "%d ms"],
    "monitor.container": ["In a container (%@): some numbers may be the host machine’s", "运行在容器（%@）中，部分数值可能是宿主机的", "コンテナ（%@）内で動作中：一部の数値はホストマシンのものかもしれません", "Dans un conteneur (%@) : certains chiffres peuvent être ceux de la machine hôte", "In einem Container (%@): Manche Werte können die der Host-Maschine sein"],
    "monitor.cores": ["%d cores", "%d 核", "%d コア", "%d cœurs", "%d Kerne"],
    "monitor.waiting": ["Waiting for the connection…", "等待连接…", "接続を待っています…", "En attente de la connexion…", "Warte auf die Verbindung…"],
    "monitor.starting": ["Reading the server…", "正在读取服务器…", "サーバーを読み取っています…", "Lecture du serveur…", "Server wird gelesen…"],
    "monitor.disconnected": ["Disconnected. It picks up again when the connection is back.", "已断开，连接恢复后自动继续。", "切断されました。接続が戻ると再開します。", "Déconnecté. Reprend quand la connexion revient.", "Getrennt. Es geht weiter, sobald die Verbindung zurück ist."],
    "monitor.unsupported": ["Server Status supports Linux and macOS. This computer runs %@.", "服务器状态支持 Linux 和 macOS，这台电脑是 %@。", "サーバーの状態は Linux と macOS に対応しています。このコンピュータは %@ です。", "État du serveur prend en charge Linux et macOS. Cet ordinateur utilise %@.", "Serverstatus unterstützt Linux und macOS. Dieser Computer läuft mit %@."],
    "monitor.failed": ["Couldn’t read the server", "无法读取服务器", "サーバーを読み取れません", "Impossible de lire le serveur", "Server konnte nicht gelesen werden"],
    "monitor.retry": ["Try Again", "重试", "再試行", "Réessayer", "Erneut versuchen"],
    "monitor.every": ["Every %d s", "每 %d 秒", "%d 秒ごと", "Toutes les %d s", "Alle %d s"],
    "monitor.paused": ["Paused", "已暂停", "一時停止中", "En pause", "Pausiert"],
    "monitor.cpu.user": ["User", "用户", "ユーザ", "Utilisateur", "Benutzer"],
    "monitor.cpu.system": ["System", "系统", "システム", "Système", "System"],
    "monitor.cpu.iowait": ["I/O wait", "IO 等待", "I/O 待ち", "Attente E/S", "E/A-Warten"],
    "monitor.cpu.steal": ["Steal", "虚拟机争用", "スチール", "Vol", "Steal"],
    "monitor.limit.cpu": ["limited to %@ cores", "限额 %@ 核", "%@ コアに制限", "limité à %@ cœurs", "auf %@ Kerne begrenzt"],
    "monitor.memory.used": ["Used", "已用", "使用中", "Utilisée", "Belegt"],
    "monitor.memory.cache": ["Cache", "缓存", "キャッシュ", "Cache", "Cache"],
    "monitor.swap": ["Swap", "交换区", "スワップ", "Swap", "Auslagerung"],
    "monitor.used.of": ["%@ of %@", "%@ / %@", "%@ / %@", "%@ sur %@", "%@ von %@"],
    "monitor.limited": ["Container limit", "容器限额", "コンテナの上限", "Limite du conteneur", "Container-Limit"],
    "monitor.down": ["Download", "下载", "受信", "Réception", "Empfangen"],
    "monitor.up": ["Upload", "上传", "送信", "Envoi", "Senden"],
    "monitor.disk.io": ["Read & write", "读写", "読み書き", "Lecture et écriture", "Lesen und Schreiben"],
    "monitor.read": ["Read", "读取", "読み取り", "Lecture", "Lesen"],
    "monitor.write": ["Write", "写入", "書き込み", "Écriture", "Schreiben"],
    "monitor.gpu.util": ["Usage", "使用率", "使用率", "Utilisation", "Auslastung"],
    "monitor.temps": ["Temperatures", "温度", "温度", "Températures", "Temperaturen"],
    "monitor.hot": ["Hot", "过热", "高温", "Chaud", "Heiß"],
    "monitor.processes": ["Processes", "进程", "プロセス", "Processus", "Prozesse"],
    "monitor.foot": ["Read-only commands over this connection, only while this page is open. Programs show by name only, never their arguments. Nothing is saved.", "只在这个页面开着时，通过当前连接运行只读命令。进程只显示名字，不显示参数。数据不保存。", "このページを開いている間だけ、この接続で読み取り専用のコマンドを実行します。プロセスは名前だけを表示し、引数は表示しません。データは保存しません。", "Commandes en lecture seule par cette connexion, seulement tant que cette page est ouverte. Les programmes n’apparaissent que par leur nom, jamais avec leurs arguments. Rien n’est enregistré.", "Schreibgeschützte Befehle über diese Verbindung, nur solange diese Seite offen ist. Programme erscheinen nur mit Namen, nie mit ihren Argumenten. Es wird nichts gespeichert."],
    "monitor.interval": ["Refresh", "刷新频率", "更新間隔", "Actualisation", "Aktualisierung"],
    "monitor.seconds": ["%d s", "%d 秒", "%d 秒", "%d s", "%d s"],
    "monitor.processes.none": ["No matching processes", "没有匹配的进程", "一致するプロセスはありません", "Aucun processus correspondant", "Keine passenden Prozesse"],
    "monitor.processes.shown": ["The busiest %d of %d running", "显示最忙的 %d 个，共 %d 个在运行", "%d 個を表示（実行中 %d 個）", "Les %d plus actifs sur %d en cours", "Die %d aktivsten von %d laufenden"],
    "monitor.processes.matched": ["%d matching", "匹配 %d 个", "%d 件一致", "%d correspondant(s)", "%d Treffer"],
    "monitor.search": ["Search processes", "搜索进程", "プロセスを検索", "Rechercher des processus", "Prozesse suchen"],
    "monitor.cpu.usage": ["CPU Usage", "CPU 使用率", "CPU 使用率", "Utilisation du processeur", "CPU-Auslastung"],
    "monitor.load.title": ["CPU Load", "CPU 负载", "CPU 負荷", "Charge du processeur", "CPU-Last"],
    "monitor.load.1": ["1m", "1 分钟", "1分", "1 min", "1 Min."],
    "monitor.load.5": ["5m", "5 分钟", "5分", "5 min", "5 Min."],
    "monitor.load.15": ["15m", "15 分钟", "15分", "15 min", "15 Min."],
    "monitor.memory.title": ["Memory Usage", "内存使用", "メモリ使用量", "Utilisation de la mémoire", "Speichernutzung"],
    "monitor.network.title": ["Network Usage", "网络使用", "ネットワーク使用量", "Utilisation du réseau", "Netzwerknutzung"],
    "monitor.disk.title": ["Disk Usage", "磁盘使用", "ディスク使用量", "Utilisation des disques", "Datenträgernutzung"],
    "monitor.gpu.title": ["GPU Usage", "显卡使用", "GPU 使用率", "Utilisation du GPU", "GPU-Auslastung"],
    "monitor.gpu.driver": ["Driver", "驱动", "ドライバ", "Pilote", "Treiber"],
    "monitor.gpu.mem": ["Mem", "显存", "メモリ", "Mém.", "Speicher"],
    "monitor.gpu.fan": ["Fan", "风扇", "ファン", "Ventilateur", "Lüfter"],
    "monitor.gpu.temp": ["Temp", "温度", "温度", "Temp.", "Temp."],
    "monitor.gpu.power": ["Power", "功耗", "電力", "Puissance", "Leistung"],
    "monitor.gpu.procs": ["Processes Running", "运行的进程", "実行中のプロセス", "Processus en cours", "Laufende Prozesse"],
    "monitor.cores.label": ["Cores", "核心", "コア", "Cœurs", "Kerne"],
    "monitor.cpu.nice": ["Nice", "Nice", "Nice", "Nice", "Nice"],
    "monitor.total": ["Total", "总计", "合計", "Total", "Gesamt"],
    "monitor.pid": ["PID", "PID", "PID", "PID", "PID"],
    "monitor.process": ["Process", "进程", "プロセス", "Processus", "Prozess"],
    "monitor.user": ["User", "用户", "ユーザ", "Utilisateur", "Benutzer"],
    "monitor.cpu.col": ["CPU%", "CPU%", "CPU%", "CPU %", "CPU %"],
    "monitor.mem.col": ["Mem", "内存", "メモリ", "Mém.", "Speicher"],
    # Each program's share of the memory, a column of a wide table
    "monitor.memshare.col": ["Mem%", "内存%", "メモリ%", "Mém. %", "RAM %"],
    "monitor.all": ["All processes", "全部进程", "すべてのプロセス", "Tous les processus", "Alle Prozesse"],
    "monitor.memory.available": ["Available", "可用", "利用可能", "Disponible", "Verfügbar"],
    "monitor.memory.uncached": ["Available excl. cache", "可用（不含缓存）", "利用可能（キャッシュを除く）", "Disponible hors cache", "Verfügbar ohne Cache"],
    "monitor.gpu.vram": ["Memory", "显存", "メモリ", "Mémoire", "Speicher"],
    "monitor.latency.label": ["Latency", "延迟", "遅延", "Latence", "Latenz"],
    "monitor.ago.s": ["%ds ago", "%d 秒前", "%d秒前", "il y a %d s", "vor %d s"],
    "monitor.ago.m": ["%d min ago", "%d 分钟前", "%d分前", "il y a %d min", "vor %d Min."],
    "monitor.now": ["Now", "现在", "現在", "Maintenant", "Jetzt"],
    "monitor.folded": ["Collapsed", "已收起", "折りたたみ", "Replié", "Eingeklappt"],
    "monitor.memory.label": ["Memory", "内存", "メモリ", "Mémoire", "Arbeitsspeicher"],
    "monitor.uptime": ["Uptime", "已运行", "稼働時間", "Allumé depuis", "Laufzeit"],
    # The terminal: a link opened from its menu, and the scrollback's search
    "term.open": ["Open", "打开", "開く", "Ouvrir", "Öffnen"],
    "term.find": ["Find", "查找", "検索", "Rechercher", "Suchen"],
    "term.find.none": ["No matches", "无匹配", "一致なし", "Aucun résultat", "Keine Treffer"],
    "term.find.older": ["Previous match", "上一个", "前の一致", "Résultat précédent", "Vorheriger Treffer"],
    "term.find.newer": ["Next match", "下一个", "次の一致", "Résultat suivant", "Nächster Treffer"],
    # A program's own notification (OSC 9, OSC 777): its banner and channel
    "notice.title": ["Notification", "通知", "通知", "Notification", "Benachrichtigung"],
    "notice.channel": ["Program notifications", "程序通知", "プログラムの通知", "Notifications des programmes", "Programmbenachrichtigungen"],
}


def prototype_tables():
    """The prototype's window.I18N object, or None when research/ is absent."""
    if not os.path.exists(PROTO):
        return None
    text = open(PROTO, encoding="utf-8").read()
    match = re.search(r"window\.I18N\s*=\s*(\{.*?\});\s*\n", text, re.S)
    if not match:
        sys.exit("i18n.js: no window.I18N object")
    return json.loads(match.group(1))


def main():
    prototype = prototype_tables()
    if os.path.exists(OUT):
        with open(OUT, encoding="utf-8") as f:
            tables = json.load(f)
    elif prototype is None:
        sys.exit("no research/mobile-ui/i18n.js and no strings.json to extend")
    else:
        tables = {}
    if prototype is None:
        print("research/ absent: extending the shipped strings.json")
    for lang in LANGS:
        tables.setdefault(lang, {}).update((prototype or {}).get(lang, {}))
    for key, values in EXTRA.items():
        for lang, value in zip(LANGS, values):
            tables[lang][key] = value
    out = {lang: dict(sorted(tables[lang].items())) for lang in LANGS}
    with open(OUT, "w", encoding="utf-8") as f:
        json.dump(out, f, ensure_ascii=False, indent=1, sort_keys=True)
        f.write("\n")
    missing = [
        (lang, key)
        for key in out["en-US"]
        for lang in LANGS
        if key not in out[lang]
    ]
    print("%d keys x %d languages -> %s" % (len(out["en-US"]), len(LANGS), OUT))
    if missing:
        print("missing: %s" % missing[:10])


if __name__ == "__main__":
    main()
