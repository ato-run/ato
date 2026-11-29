# 1台のLinuxゲストでAtoをセルフホストする

この配布構成は、空のLinuxゲストでCoordinatorとWeb UIを起動し、所有者がブラウザから専用Runnerを登録するためのものです。検証用ドメイン、DB、アカウント、Runnerの作業領域を用意してください。Mailの実運用データを使う前に、独立したテストメールボックスで再起動と復元を確認します。

| 実行単位 | 配置とデータ |
|---|---|
| `web` | CaddyがHTTPSで静的PWAを配信し、同じオリジンの `/api/*`、`/v1/*`、`/health` をAPIへ転送。CA、証明書と鍵は `tls-data` に保存 |
| `api` | Node.js/Hono。SQLite・ローカルオブジェクト・認証用秘密は `api-data` に保存。LinuxゲストにAPIの生ポートを公開しない |
| `validator` | APIコンテナのネットワーク名前空間を共有する独立したRustプロセス。専用トークンでAPIのloopback上の検証用listenerに接続。APIコンテナの再起動・置き換えに追従する（[更新](#更新)） |
| Connected Runner | 専用のLinuxユーザーで実行するsystemd user service。デバイス資格情報・回復ジャーナル・Instance Volumeはゲスト側に永続化 |

WebとAPIは、Runnerの登録前、またはRunnerを止めた状態でも起動できます。利用者はDesktopを必要としません。Caddyは管理用ホストとアプリ用ワイルドカードホストを分離します。アプリ用ホストではAPIが対象Instanceのアクセスを検証し、明示したRunner ingressに短命の署名付き要求を送ります。既定の内部ingressは `https://runner.<管理ホスト>:8443` です。Caddyは署名ヘッダーを保持し、ゲスト側のRunnerが署名を検証します。

## ビルドと初回起動

Linux、Docker Engine、Docker Compose v2.17.0以上（`depends_on` の `restart`）、Git、OpenSSL、Bashが必要です。Composeの操作は必ず `./stack` を通します。Runnerを動かすユーザーにはRustのリポジトリ指定toolchain、Linuxユーザー名前空間・bubblewrap、必要なOCI実行環境を用意します。

1. `ato`、[`api`](https://github.com/ato-run/api)、[`pwa`](https://github.com/ato-run/pwa) を同じ親ディレクトリにクローンします。APIとwebのソースは open-source source tree です。ルートの `OSS_EXPORT.json` がschemaとmanifest digestを記録します。ソースは、公開リポジトリの固定したコミットのcheckout、または固定したmanifest digestのexport済みディレクトリを使います。[versions.env](versions.env) の `ATO_API_REV`、`ATO_PWA_REV` は、この配布を検証したopen-source source treeを指します。Runnerとvalidatorはどちらも `ato` からビルドし、実機で検証する組み合わせのコミットを個別に固定します。以前のmanifestで `ATO_VALIDATOR_REV` を省略した場合はRunnerと同じコミットを使用します。
2. `ato/deploy/selfhost/` で次を実行します。ソースの場所が異なる場合は `./prepare.sh /path/to/api /path/to/pwa` と指定します。`./prepare.sh` は各ソースの `OSS_EXPORT.json` とmanifestを検証し、それ以外のソース（非公開リポジトリのcheckoutなど）を拒否します。

   ```sh
   cp .env.example .env
   ./prepare.sh
   ./stack build
   ```

   初回ビルドにはコンテナ・npm・Cargoの依存が必要です。`./prepare.sh` は固定したソースを取り出し、`OSS_EXPORT.json` のmanifestを検証してから `.tmp/src/` に置き、validatorのトークンを初回に生成します。

   ソースツリーを単体で確認するには `./verify-oss-tree.sh <ディレクトリ>` を実行します。成功するとmanifest digestを表示し、`OSS_EXPORT.json` の `manifest_sha256` と一致しない場合は終了コード1で失敗します。固定したdigestとの一致も確認する場合は `./verify-oss-tree.sh <ディレクトリ> <digest>` と指定します。

   外部ネットワークのないゲストでは、ビルド端末でゲストのCPU向けに上記3つのイメージを作成し、`docker image save` で移送します。ゲストには同じ配布ディレクトリ、固定したRunnerバイナリ、Mailが指定するdigestのOCIイメージも用意し、Composeの3つのイメージを `docker image load` してください。ゲストでは次の手順から開始できます。`./start.sh` がローカルの秘密を初期化し、読み込み済みのイメージを起動します。

3. `.env` の `ATO_HOST` に所有者用DNS名、`ATO_BIND_IP` に専用ゲストのLANアドレスを設定します。管理用ホスト名と `*.apps.<管理ホスト>` を同じIPに解決するローカルDNSを設定します。既定の内部ingress名はComposeのDNS aliasに登録されます。既定のbindはloopbackです。標準443を使えない場合は `ATO_HTTPS_PORT` を変更し、URLにも同じポートを付けます。

   公開CAの証明書を使う場合は、管理用ホスト名、`*.<管理ホスト>`、`*.apps.<管理ホスト>` を含む証明書を `.tmp/tls/fullchain.pem`、秘密鍵を `.tmp/tls/privkey.pem` に置きます。秘密鍵はUID 1000だけが読めるようにします。両方がある場合、Caddyは内部CAの代わりにこの証明書を全サイトで使い、クライアントとRunnerへのCA配布（下の `selfhost-root.crt` と `ATO_RUNNER_API_CA_FILE`）は不要です。VPN内のアドレスだけを公開DNSに登録する構成では、DNS-01で発行して更新のたびに置き換え、`./stack restart web` で読み直します。

   ```sh
   ./start.sh
   ./stack ps
   cp .tmp/trust/root.crt selfhost-root.crt
   openssl x509 -in selfhost-root.crt -noout -sha256 -fingerprint
   curl --fail --cacert selfhost-root.crt https://ato.home.arpa/health
   ```

   別端末にはこの公開CA証明書だけを転送し、指紋を照合してからOSまたはブラウザの信頼ストアに追加します。管理用ホストとポートは以降同じ値を使用します。

4. 最初の所有者をホスト端末のBashで作成します。パスワードは12〜128文字の1行です。既存の所有者がいる場合はコマンドが失敗し、データを保持します。

   ```bash
   read -rs -p 'Owner password: ' password
   echo >&2
   printf '%s\n' "$password" | ./stack run --rm --no-deps -T api create-owner owner@example.org
   unset password
   ```

   別端末のブラウザで `https://ato.home.arpa` を開き、所有者としてログインします。

## 更新

配布ディレクトリのファイルと `versions.env` を新しいものに置き換え、次を実行します。`.env`、`compose.local.yaml`、`.tmp/` は置き換えません。

```sh
./prepare.sh
./stack build
./start.sh
./stack ps
```

`./stack ps` で `api` と `validator` が `healthy` であることを確認します。イメージが変わったサービスだけが作り直されます。APIを作り直してもRunnerと実行中のRunは止まりません。

APIが `Coordinator schema differs from this release; run "migrate-schema" on the host` と出して起動しない場合は、データベースの形式がこのリリースと異なります。APIを止めてから移行します。

```sh
./stack stop api
./stack run --rm --no-deps -T api migrate-schema --dry-run
./stack run --rm --no-deps -T api migrate-schema
./start.sh
```

`--dry-run` は確認だけを行い、何も変更しません。移行は、このリリースの表・索引・トリガーがすべて同じ定義で既に存在する場合だけ進みます。先にデータディレクトリへ `coordinator.pre-migrate-<旧ハッシュの先頭8文字>.sqlite` を作成し、データは削除しません。以前のリリースが作った不要な表は残ります。元に戻すには、APIを止め、このバックアップを `coordinator.sqlite` に戻して以前のリリースを起動します。

validatorはAPIコンテナのネットワーク名前空間に入って動作します。APIコンテナが再起動または作り直されると、その名前空間は新しいものに替わります。古い名前空間に残ったvalidatorは `running` と表示されたまま検証用listenerに到達できず、検証ジョブを取得しません。配布は次の3つでvalidatorを追従させます。

| 契機 | 追従の仕組み |
|---|---|
| `./stack up`・`start`・`restart`（`./start.sh` を含む） | 実行後に `./stack` がvalidatorの接続先コンテナと起動時刻をAPIと照合し、一致しなければvalidatorを作り直す。Composeの `depends_on.restart` も同じ操作でvalidatorを再起動する |
| APIプロセスの異常終了によるDockerの自動再起動 | validatorが検証用listenerに30秒到達できなければ終了し、Dockerの再起動でAPIの現在の名前空間に入り直す |
| 上記以外（`docker restart`、`docker compose` の直接実行） | 追従しない。`./stack ps` のvalidatorが `unhealthy` になるので `./stack up -d` を実行する |

## サインインとメール

APIの設定は `.env` に書きます。メールとサインイン方式の設定は、`versions.env` の `ATO_API_REV` がそれらを実装したリビジョンの場合に有効です。`compose.yaml` は次の変数を、`.env` に書かれているものだけAPIコンテナへ渡します。

| 変数 | 内容 |
|---|---|
| `ATO_AUTH_METHODS`、`ATO_AUTH_AUTO_METHODS` | 有効にするサインイン方式（既定は `password`） |
| `ATO_MAIL` | `none`（既定）、`smtp`（外部のSMTPサーバー）、`ato_mail`（同じインストールのMailアプリ） |
| `ATO_MAIL_SMTP_HOST`、`ATO_MAIL_SMTP_PORT`、`ATO_MAIL_SMTP_TLS`、`ATO_MAIL_SMTP_USERNAME`、`ATO_MAIL_FROM` | 送信に使うサーバーと差出人 |
| `ATO_MAIL_SMTP_PASSWORD_FILE`、`ATO_MAIL_SMTP_CA_FILE` | コンテナ内の絶対パス。ファイルは下の `compose.local.yaml` で渡す |
| `ATO_FIXED_TCP_BIND_ADDRESSES` | validatorが到達できる固定TCPのbindアドレスを明示する場合に指定 |

このホスト固有の追加（秘密ファイル、ホスト名の割り当て、追加のmount）は `compose.local.yaml` に書きます。このファイルがあれば `./stack` はすべての操作に `-f compose.local.yaml` を加えます。配布の更新で上書きされず、Gitの管理対象にもなりません。[compose.local.example.yaml](compose.local.example.yaml) を雛形にしてください。

APIは内部ネットワーク `control` だけに接続し、外部への経路を持ちません。メールサーバーへの接続は、サーバー名を `control` のホスト側アドレス（`docker network inspect ato-selfhost_control` のGateway）に割り当てて行います。割り当ては `compose.local.yaml` の `extra_hosts` に書きます。validatorも同じ割り当てを使います。

- `ATO_MAIL=ato_mail`: Mailアプリの固定TCP listener（[Mailの実機検証](#mailの実機検証)）をそのGatewayアドレスにbindし、Mailのホスト名を割り当てます。
- `ATO_MAIL=smtp`: 管理者がホストに転送用のsocketを1つ設置します。`control` のサブネットからGatewayの指定ポートへ来た接続だけを、指定した1つのSMTPサーバーとポートへ中継します。TLSはAPIとSMTPサーバーの間で終端し、証明書は `ATO_MAIL_SMTP_HOST` の名前で検証されます。APIにそれ以外の外向き経路は加わりません。

  ```sh
  docker network inspect -f '{{range .IPAM.Config}}{{.Gateway}} {{.Subnet}}{{end}}' ato-selfhost_control
  ./install-smtp-egress.sh --print 172.18.0.1:587 smtp.example.com:587 172.18.0.0/16
  sudo ./install-smtp-egress.sh 172.18.0.1:587 smtp.example.com:587 172.18.0.0/16
  ```

  `--print` は設置するsystemd unitを表示するだけです。listenするポートは `ATO_MAIL_SMTP_PORT` と同じにします。送信元の制限（`IPAddressAllow`）にはcgroup v2が必要です。取り外しは `sudo ./install-smtp-egress.sh --remove` です。

設定後に `./start.sh` を実行し、`./stack run --rm --no-deps -T api mail-test <宛先>` で送信を確認します。

### パスキー

パスキーを使うには、`ATO_AUTH_METHODS` に `passkey` を含めます。relying party は管理用ホスト名（`ATO_HOST`）です。管理用ホスト名を変えると登録済みのパスキーは使えないため、常に同じ名前の `https://` URL を開きます。パスキーの追加・削除には、5分以内に認証したセッションが必要です。時間がたっている場合は、いったんサインインし直してください。

### Tailscale

tailnet 内の端末の Tailscale ID でサインインする場合は、`.env` で Tailscale profile と WhoIs による検証を有効にします。

```sh
COMPOSE_PROFILES=tailscale
ATO_AUTH_METHODS=passkey,password,trusted_proxy
ATO_AUTH_AUTO_METHODS=trusted_proxy
ATO_TRUSTED_PROXY_PROVIDER=tailscale
ATO_TRUSTED_PROXY_VERIFY=tailscale_whois
ATO_TRUSTED_PROXY_TAILSCALE_SOCKET=/run/ato-whois/whois.sock
ATO_TAILSCALE_HOSTNAME=ato-selfhost
```

sidecar のイメージは配布物に含まれないため、初回と更新後に一度取得します。外部ネットワークのないゲストでは、ビルド端末で同じ digest のイメージを取得して `docker image load` します。

```sh
./stack pull tailscale
```

`./start.sh` は `web` の後に `tailscale` と `whois` を起動します。sidecar のログインは、`.env` の `TS_AUTHKEY` を設定してから `./start.sh` を実行するか、起動後に次を実行します。

```sh
./stack exec tailscale tailscale up
```

sidecar の tailnet アドレスは `./stack exec tailscale tailscale ip -4` で確認できます。管理用ホスト名とアプリ用ワイルドカード名（既定は `*.apps.<管理用ホスト>`）が、このアドレスを指すように DNS を設定します。tailnet から管理画面を開いた後、所有者と tailnet のログインを対応付けます。

```sh
./stack run --rm --no-deps -T api link-identity OWNER_EMAIL tailscale TAILNET_LOGIN
```

tailnet のログインは所有者のメールアドレスと異なることがあります。メールアドレスが一致しても自動ではリンクされないため、`link-identity` で明示的に対応付けます。対応付けを解除するときは `unlink-identity`、一覧を確認するときは `list-identities` を同じ形で実行します。

`127.0.0.1:8444` の専用 listener に到達できるのは、`web` コンテナのネットワーク名前空間を共有する `tailscale` コンテナだけです。ホストにインストールした tailscaled は公開 listener へ TCP を中継することしかできず、`trusted_proxy` の身元判定には使われません。`ATO_TRUSTED_PROXY_VERIFY=header` を指定すると `./start.sh` は起動を拒否します。

## アプリを常駐させる

Runの準備完了とContractの検証成功は、そのアプリが動き続けることを意味しません。取り込み時の起動や「Run」で始めたRunは、開始から60分でRunnerが終了し、自動では再開しません。動かし続けるアプリは、所有者がSettingsの「Keep running」を選ぶか、`PATCH /v1/compute-instances/<Instance ID>/runtime-policy` に `{"mode":"always_on","desired_state":"running"}` を送って常駐を指定します。指定すると現在のRunは停止し、更新可能な実行許可を持つRunに置き換わります。

常駐しているかどうかは、Composeの操作者がホストで確認します。

```sh
acceptance/residency.sh "$instance_id"
```

終了コード0は次のすべてが成り立つ場合だけです。ポリシーが `always_on`／`running` で調整状態が `running`、そのRunに現在のポリシー世代で発行された有効期限内の実行許可があり、leaseが `ready` で停止要求がない。成り立たない条件はJSONの `reasons` に出力されます。数分おいて再実行し、`authorization_generation` が増えていればRunnerが実行許可を更新しています。

## Runnerの登録と再接続

同じゲストではCaddyとRunnerの間に専用Unix socketを使用します。Runnerユーザーで `install -d -m 0711 "$HOME/.local/share/ato-selfhost/ingress"` を実行し、その絶対パスを `.env` の `ATO_RUNNER_INGRESS_DIR` に設定して `./start.sh` を再実行してください。Caddyコンテナにはこのディレクトリだけを読み取り専用でmountします。systemdのsocket proxyが各リクエストをloopback上の署名gateへ中継します。外部ホストのRunnerを追加する場合は、APIからそのホスト専用のTLS ingressへの経路を用意し、`ATO_RUNNER_INGRESS_ORIGIN` と `ATO_RUNNER_PUBLIC_BASE_URL` を揃えます。同じゲストで複数のRunnerを動かす場合は、[複数のアプリを同時に動かす](#複数のアプリを同時に動かす)を参照してください。

同一ゲストでもRunner専用の非特権ユーザーで操作してください。次の例はLinux上のこのユーザーのホームにインストールします。別ホストへRunnerを増やす場合は同じソースと公開CAを移送し、新しい登録コードを使用します。

```bash
. ./versions.env
cargo install --locked --path ".tmp/src/$ATO_RUNNER_REV/apps/connected-realization-worker"
install -d -m 0700 "$HOME/.config/ato-selfhost" "$HOME/.config/systemd/user"
install -m 0644 selfhost-root.crt "$HOME/.config/ato-selfhost/root.crt"
(
  umask 077
  printf '%s\n' 'ATO_API_URL=https://ato.home.arpa' \
    "ATO_RUNNER_API_CA_FILE=$HOME/.config/ato-selfhost/root.crt" \
    'ATO_RUNNER_PUBLIC_BASE_URL=https://runner.ato.home.arpa:8443' \
    > "$HOME/.config/ato-selfhost/runner.env"
)
install -m 0644 ato-selfhost-runner.service ato-selfhost-ingress.{socket,service} \
  ato-selfhost-runner@.service ato-selfhost-ingress@.{socket,service} \
  "$HOME/.config/systemd/user/"
mkdir -p -m 0700 "$HOME/.local/share/ato-selfhost/"{work,volumes}
"$HOME/.cargo/bin/ato-connected-realization-worker" doctor \
  --work-root "$HOME/.local/share/ato-selfhost/work" \
  --state-volume-root "$HOME/.local/share/ato-selfhost/volumes" \
  --require-explicit-runtime-placement
```

`runner.env` はRunner所有者が作成する設定です。systemdとBashの双方で読めるリテラルの値と絶対パスを使用します。rootless Dockerを使う場合は、専用ユーザーの実際の `DOCKER_HOST` もここに設定してください。ユーザー名前空間、OCI、永続Volumeの可否は実際の診断と登録後のheartbeatで確認します。ワークロードにゲストのDockerソケット、CAの秘密鍵、Runnerの資格情報を渡さないでください。

所有者のブラウザで `/runners` から登録コードを発行します。ゲスト上で次を実行し、入力待ちになったらそのコードを貼り付けます。

```sh
./enroll-runner.sh
systemctl --user daemon-reload
systemctl --user enable --now ato-selfhost-ingress.socket ato-selfhost-runner.service
journalctl --user -u ato-selfhost-runner.service -n 20
```

ホストの管理者は、ログイン前から起動できるよう専用ユーザーのlingeringと、ゲスト起動時のDocker起動を設定します。登録後はデバイス鍵と資格情報を使って同じRunnerに再接続します。ブラウザでRunner ID、heartbeat、利用可能な実行方式と容量を確認してください。

## 複数のアプリを同時に動かす

Runnerのプロセス1つは、同時に1つのRunだけを実行します。1台のゲストで複数のアプリを同時に動かすには、Runnerを1〜9の番号で追加し、アプリごとに使うRunnerを明示して取り込みます。Runner 0は現在のファイル、ユニット名、ポート、保存先のまま変更しません。追加したRunnerもそれぞれ独立したRunnerとして登録され、ゲスト全体のリソースを報告します。

追加のRunner k（kは1〜9）が使うポートは次のとおりです。Runner 4以降も同じ規則で、公開HTTPSは8444+k、surfaceは8420+k、hidden surfaceは18430+k、surface targetは18440+kです。公開HTTPSのポートはゲストの外へ公開しません。APIだけが `control` ネットワーク上で `runner.<管理ホスト>` の同じホスト名に接続します。

| 用途 | Runner 1 | Runner 2 | Runner 3 |
|---|---|---|---|
| 公開HTTPS（Caddy、API専用） | 8445 | 8446 | 8447 |
| surface（systemd-socket-proxydの転送先） | 127.0.0.1:8421 | 127.0.0.1:8422 | 127.0.0.1:8423 |
| hidden surface（Contract検証用） | 127.0.0.1:18431 | 127.0.0.1:18432 | 127.0.0.1:18433 |
| surface target | 127.0.0.1:18441 | 127.0.0.1:18442 | 127.0.0.1:18443 |

Runnerユーザーで、Runner kの設定ファイル `~/.config/ato-selfhost/runner-k.env` を作ります。`ATO_API_URL` と `ATO_RUNNER_API_CA_FILE` はRunner 0と同じ値です。`ATO_RUNNER_PUBLIC_BASE_URL` はRunner kの公開HTTPSポートに合わせます。固定TCPの設定（`ATO_RUNTIME_NETWORK_CONTROLS`、`ATO_RUNTIME_FIXED_TCP_ALLOWLIST`）は書きません。Mailの固定TCP listenerはRunner 0だけに残します。

```bash
(
  umask 077
  printf '%s\n' \
    'ATO_API_URL=https://ato.home.arpa' \
    "ATO_RUNNER_API_CA_FILE=$HOME/.config/ato-selfhost/root.crt" \
    'ATO_RUNTIME_SURFACE_LISTEN=127.0.0.1:8421' \
    'ATO_RUNTIME_HIDDEN_SURFACE_LISTEN=127.0.0.1:18431' \
    'ATO_RUNTIME_SURFACE_TARGET=127.0.0.1:18441' \
    'ATO_RUNNER_PUBLIC_BASE_URL=https://runner.ato.home.arpa:8445' \
    > "$HOME/.config/ato-selfhost/runner-1.env"
)
./enroll-runner.sh 1
systemctl --user daemon-reload
systemctl --user enable --now ato-selfhost-ingress@1.socket ato-selfhost-runner@1.service
journalctl --user -u ato-selfhost-runner@1.service -n 20
```

Runner 2、3も同じ形で、ユニット名と上の表の4つの値をkに合わせます。登録コードはRunnerごとに新しく発行します。登録後のRunner ID、heartbeat、実行方式と容量は所有者のブラウザの `/runners` で確認します。

`.env` に、追加したRunnerの公開HTTPSオリジンを `ATO_RUNNER_INGRESS_ORIGINS` としてカンマ区切りで設定し、`./start.sh` を実行します。Runner 0のオリジンは従来どおり `ATO_RUNNER_INGRESS_ORIGIN` から読まれ、両方に書いたオリジンは1つとして扱われます。APIは設定されたオリジンにだけアプリを転送します。

```
ATO_RUNNER_INGRESS_ORIGINS=https://runner.ato.home.arpa:8445,https://runner.ato.home.arpa:8446,https://runner.ato.home.arpa:8447
```

アプリの取り込み時に、動かすRunnerを明示して配置します（placement `user_runner`、対象の `runner_id`）。Runner 0を選んだアプリは従来と同じです。同じRunner上の2つのアプリは同時ではなく1つずつ実行されるため、同時に動かすアプリの数だけRunnerを追加してください。

## バックアップと復元

所有者はRunnerをDrainし、実行中のアプリを保存・停止して停止確認を待ちます。バックアップ中はRunnerとComposeサービスを停止します。下記は管理面のコールドバックアップ例です。バックアップ先は管理者だけが読める暗号化された領域を指定してください。

```sh
umask 077
backup=/secure/backup/ato-selfhost
mkdir -p "$backup"
./stack stop
./stack run --rm --no-deps -T --entrypoint tar api -C /var/lib/ato-api -cf - . > "$backup/api.tar"
./stack run --rm --no-deps -T --entrypoint tar web -C /data -cf - . > "$backup/tls.tar"
cp .env versions.env .tmp/secrets/validator_token "$backup/"
cp -R .tmp/mail-ca "$backup/"
```

Runnerではsystemdサービスの停止後、専用ユーザーの `~/.local/share/ato-selfhost`（work、volumes、identityと、追加Runnerの `runners/`）と `~/.config/ato-selfhost` をアクセス制限付きで別途保存します。同じデバイス資格情報を複製した2台を同時起動しないでください。

空の復元先で同一バージョンのイメージ、同じDNS名、保存済みの `.env` を用意します。`./init-runtime.sh` 実行後、保管した専用トークンを `.tmp/secrets/validator_token` に0444で配置し（親ディレクトリは0700）、保管したMailの公開CAを `.tmp/mail-ca/` に戻します。APIやCaddyを初めて起動する前に、**空の専用volume**に復元します。

```sh
./stack run --rm --no-deps -T --entrypoint tar api -C /var/lib/ato-api -xf - < "$backup/api.tar"
./stack run --rm --no-deps -T --entrypoint tar web -C /data -xf - < "$backup/tls.tar"
./start.sh
```

Runnerの同じユーザー・権限でデータと資格情報を戻し、元のホストを停止したうえでサービスを開始します。管理者ログイン、CAの指紋、Runner ID、Instanceの同じURL、実メールの保存内容を照合します。SQLiteだけを戻してオブジェクトやVolumeの復元を省くと、アプリの再開は確認できません。

## Mailの実機検証

[samples/ato-mail](../../samples/ato-mail/) のD1はlinux/amd64です。固定イメージと外部Binding（TLS、SMTP relay、固定TCPポート）、Instanceの永続Volume、別オリジンのRun Surfaceを専用ゲスト向けに用意する必要があります。[ブラウザ用サンプル](../../samples/ato-mail-browser/) はMissiveとStalwartで受信箱を表示する別の検証対象です。

内部CAでMailを試す場合は、検証用の公開CAをDER化し、`openssl dgst -sha256` で照合した `<64 hex>.der` を `.tmp/mail-ca/` に0644で配置します。validatorはここを読み取り専用で参照し、CLIで同じ条件を試すときは `ATO_TLS_ROOT_DIR` に同じ公開証明書ディレクトリを指定します。検証用の作業コピーの4つのTLS観測に `use = "ato.contract.tls-pinned-root@1"`、`root_ca_digest = "sha256:<64 hex>"` と検証用ホスト名を明記して、新しいbundleをsealします。CA秘密鍵は配布物・binding・validatorに含めません。[固定rootのTLS観測](../../docs/rfcs/draft/PINNED_TLS_ROOT_OBSERVATION.md)

管理者は、検証済みの同じRustリビジョンから `ato-egress-firewall-status` をビルドし、rootだけが変更できる `/usr/local/libexec/ato-egress-firewall-status` に配置します。配布の `ato-egress-firewall.service`、`ato-egress-firewall-status.socket`、`ato-egress-firewall-status@.service` をroot所有のsystem unitとして配置します。前者は管理者が有効化するboot時の設定で、ato専用bridgeの先頭2ルール（1080/TCPを許可、そのほかを拒否）を設定します。後者は引数や要求本文を受け付けず、起動時点のINPUTルールの検査結果だけを返します。Runner起動前に管理者は設定unitとstatus socketを有効化・起動します。Runnerユーザーとワークロードにsudo権限は必要ありません。Runner設定の `ATO_RUNNER_EGRESS_FIREWALL_MODE=verify-only` はこの読み取り専用socketで検査し、規則の欠落・順序違い・検査不能ならネットワーク実行を開始しません。

Composeと1枠のMail Runnerが同一Docker Engineを使う構成では、Composeの2ネットワークとRunの2ネットワークにそれぞれ1サブネットを確保します。以下はデフォルトbridgeが `172.17.0.0/16`、Composeが `172.18.0.0/16` と `172.19.0.0/16` を使う専用ゲストの例です。空のゲストで、LAN・VPN・既存ネットワークとの重複を確認し、Composeを初めて起動する前に管理者が対象Engineの `daemon.json` に設定を組み込みます。既存ネットワークは再作成するまで割り当てを保持します。[Dockerのサブネット割り当て](https://docs.docker.com/engine/network/#subnet-allocation)

```json
{
  "bip": "172.17.0.1/16",
  "default-address-pools": [
    {"base": "172.18.0.0/16", "size": 16},
    {"base": "172.19.0.0/16", "size": 16},
    {"base": "172.20.0.0/16", "size": 16},
    {"base": "172.21.0.0/16", "size": 16}
  ]
}
```

管理者がEngineに設定を反映した後、`docker network inspect` でComposeの使用サブネットを照合します。例では残り2サブネットが各Runの内部bridgeに割り当てられます。RunnerがStalwartにTCPを転送するとき、カーネルは接続先bridgeのgatewayを送信元に選びます。Stalwartの `STALWART_TRUSTED_PROXY_NETWORKS` には、Run用に予約したgatewayだけを単一アドレスのCIDRで設定します。この例では `172.20.0.1/32,172.21.0.1/32` です。

Mailの固定TCP listenerを割り当てる場合は、他サービスで使用していないゲスト側のIP・ポートを確認します。同居構成のvalidatorから到達できるcontrol bridgeのゲスト側アドレスを使用できます。Runnerの `runner.env` に `ATO_RUNTIME_NETWORK_CONTROLS=true` と `ATO_RUNTIME_FIXED_TCP_ALLOWLIST=<IP>:<port>,...` を指定し、heartbeatの固定TCP・egress能力を確認します。

起動後、`docker inspect "$stalwart_container"` の `NetworkSettings.Networks` でStalwartの実アドレスとネットワークを調べます。Runnerと同じネットワーク名前空間で `ip route get "$stalwart_ip"` の `src` が信頼済みgatewayであることを確認してください。ゲスト管理者は `nsenter -t "$(docker inspect -f '{{.State.Pid}}' "$stalwart_container")" -n ip route get "$gateway"` でコンテナからの戻り経路を確認できます。その後、固定listenerを通してTLSハンドシェイクと実際のIMAPログインを確認します。

所有者は対象Runnerを明示してInstanceを停止状態で作成します。運用者は `./stack run --rm --no-deps -T api configure-network INSTANCE_ID RUNNER_ID /run/policy.json` に、読み取り専用でマウントしたポリシーを渡します。ファイルをマウントする実行例です。

```sh
./stack run --rm --no-deps -T -v "$PWD/policy.json:/run/policy.json:ro" api \
  configure-network "$instance_id" "$runner_id" /run/policy.json
```

`fixed_tcp` の各要素はdeclared `port_id`、`bind_ip`、`port` を持ち、`egress` の各要素はdeclared `binding_id`、`destination_ipv4`、`ports` を持ちます。relay宛先・SNI・CAを試験用Dと揃え、メールの資格情報はInstanceのBindingとして設定します。`mail_data` に初期State Revisionを結合する場合は、v4のsaved-state bundleまたはホストの初期化経路が必要です。

初回の Mail 用に別途 Stalwart を起動し、[サンプルの設定手順](../../samples/ato-mail/README.md#staging-configuration-operator-steps)でテストドメイン、メールボックス、listener、Binding の環境変数参照を作成します。PROXY v2 を受ける listener は、実際に転送する Runner のアドレスを `/32` で登録します。初期化用の Stalwart を正常終了し、書込が止まったデータディレクトリと、同じ設定用に作ったアプリ単体の bundle を用意します。

次のコマンドを `ato` のルートで実行すると、既存の Rust exporter がデータを `mail_data` に結合して v4 bundle を作ります。`stopped_store` は作成した専用ストア、`mail_app` は元の bundle、`output` は未使用の出力先です。出力には指定ストア内のメールとアカウント情報が含まれるので、その所有者が管理します。TLS 私有鍵やリレーパスワードはストアの外に置き、起動時に Binding で渡します。

```sh
cargo run --locked -p ato-portable-application --example seed_filesystem_slot -- \
  "$mail_app" mail_data "$stopped_store" "$output"
```

1. Cloudflareと商用ato.runへの通信を遮断します。操作端末とRunnerはローカルDNS、管理用URL、アプリ用URL、テストに必要なMail endpointだけへ到達できるようにします。
2. 別端末から所有者としてログインし、Runnerを明示的に選択してMailのテストInstanceを起動します。検証receiptに同一bundle digest、ContractRef、選択Derivation、今回のattempt、`fully_satisfied=true` があることを確認します。続けて[常駐を指定](#アプリを常駐させる)し、置き換わったRunの検証成功と `acceptance/residency.sh` の終了コード0を確認します。開始から60分を過ぎても同じRunが動いていることを確認します。
3. [メールボックス照合](acceptance/mailbox.py)を使って専用テストアカウントの下書きを保存します。アプリを保存・再開後、同じアプリURLから同じメールを確認します。
4. 専用ゲストを再起動し、同じオリジン・Runner ID・Instance・保存内容と新しい実行attemptを確認します。`acceptance/residency.sh` が再び終了コード0を返すことを確認します。続けて空の環境へのバックアップ復元で同じ確認を行います。

このディレクトリの設定やHTTPのhealth応答だけでは、Mailの登録・Surface経由のログイン・保存・再起動復旧の結果は確定しません。
