<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="docs/assets/logo-dark.svg">
    <img src="docs/assets/logo-light.svg" alt="Logo Featherpost: ngòi bút khắc chữ f" width="96" height="96">
  </picture>
</p>

<h1 align="center">Featherpost</h1>

**Blog tự host, siêu nhẹ.** Chỉ cần 1 container và SQLite; có trang quản trị, đổi theme ngay trong admin, và đăng được bài HTML tĩnh như một kiểu bài chính thức.

[English](README.md)

> ⚠️ **Trạng thái: v0.4.0-rc.13 (alpha).** Bản phát hành thử của v0.4; không có bản v0.3.0 riêng, phần việc của v0.3 phát hành cùng v0.4. Ngoài những gì có từ v0.1 (trình soạn bài, bảng điều khiển quản trị, blog công khai với theme mặc định tiếng Anh và tiếng Việt, tag, tìm kiếm, RSS, sitemap, hẹn giờ đăng và xem trước, đóng gói Docker với ba chế độ triển khai), bản này có thêm: tải theme lên, kho theme và bộ công cụ làm theme, bài HTML tĩnh, nhập Markdown và HTML, thư viện ảnh với các cỡ WebP và ảnh bìa, font cho blog, theo dõi dung lượng kèm công cụ dọn dẹp và cảnh báo qua email hoặc Telegram, sao lưu lên Google Drive hoặc S3, và tải bản export toàn bộ để khôi phục trên máy chủ khác bằng `fpost restore --file`. Bản này cũng có thêm nhiều tài khoản với ba vai trò (quản trị viên, biên tập viên, tác giả), link mời gắn với một email chỉ nhận được bằng đúng tài khoản Google đó, và đăng nhập bằng Google; trang Giới thiệu, trang portfolio kèm PDF tải về, ở `/portfolio` hoặc trên domain riêng, nhật ký thao tác, thống kê lượt xem do blog tự đếm, và khôi phục mặc định mà vẫn giữ bài viết và ảnh. Đây là phần mềm alpha: chưa nên dùng cho các trang web quan trọng.

## Vì sao chọn Featherpost?

| | WordPress | Ghost | Static site generator | **Featherpost** |
|---|---|---|---|---|
| Thành phần chạy | PHP + MySQL | Node + MySQL | không (cần build) | **1 binary Rust + SQLite** |
| Trang quản trị | ✅ | ✅ | ❌ | ✅ |
| Đổi theme trong admin | ✅ | ✅ | ❌ | ✅ |
| Bài HTML tĩnh độc lập | phải xoay xở | phải xoay xở | ✅ | ✅ cô lập trên origin riêng |
| Phần cứng | máy chủ nào chạy được PHP | 1 GB+ RAM | gì cũng được | **VPS nhỏ** |

Mục tiêu: tốn ít bộ nhớ, không cần database riêng, mặc định an toàn, không gửi dữ liệu thống kê về đâu cả, và dữ liệu của bạn luôn mang đi được.

## Chạy thử nhanh (trên máy cá nhân)

```bash
docker run --rm -p 3000:3000 -v featherpost-data:/data ghcr.io/featherpost/featherpost:0.4.0-rc.13
# mở http://localhost:3000 và http://localhost:3000/admin
```

Trước khi có v0.4.0 chính thức, chỉ có các bản phát hành thử, mỗi bản dùng tag đầy đủ của nó; tag `0.4` và `latest` sẽ có cùng bản chính thức.

Hoặc chạy từ mã nguồn (Rust 1.100+):

```bash
npm --prefix web ci && npm --prefix web run build   # bundle trình soạn thảo; cần Node 24
cargo run
# DATA_DIR mặc định là ./data, BIND_ADDR là 0.0.0.0:3000, DEPLOY_MODE là local
```

Chỉ cần Node 24 để build bundle trình soạn thảo; không có Node thì `cargo run` vẫn chạy (bản giả được nhúng và `cargo` in cảnh báo), nhưng trình soạn thảo sẽ không tải được.

### Lần chạy đầu tiên

Khi chưa có tài khoản nào, Featherpost in ra log một link dùng một lần:

```
first-run setup: open /admin/setup?token=… on the admin host
```

Mở link đó trên domain admin (chạy trên máy: `http://localhost:3000/admin/setup?token=…`) để tạo tài khoản quản trị và đặt tên site. Link hết hiệu lực khi đã có tài khoản. Muốn dùng dòng lệnh: `fpost create-admin --username you` rồi nhập mật khẩu; lệnh này cũng dùng để đặt lại mật khẩu khi quên (xem [CLI](#cli)).

### Thêm người cùng viết

Quản trị viên mời người khác ở mục **Thành viên** trong admin: nhập địa chỉ email, chọn vai trò, và nhận một link dùng một lần, còn hạn 48 giờ. Link chỉ dùng được với tài khoản Google có đúng địa chỉ email đã xác nhận đó: người được mời mở link, chọn "Tiếp tục với Google", rồi đặt tên hiển thị, tên đăng nhập và mật khẩu (mật khẩu dùng khi không đăng nhập được bằng Google). Người khác mở link thì không nhận được gì. Mời người cần có client Google nêu ở [Đăng nhập Google và Drive](#đăng-nhập-google-và-drive). Có ba vai trò:

| Vai trò | Làm được gì |
|---------|-------------|
| Quản trị viên | mọi thứ, kể cả giao diện blog, Lưu trữ, sao lưu, Thành viên và Cài đặt |
| Biên tập viên | sửa, đăng và xoá bài của mọi người (cả trong thùng rác), tải bài HTML lên, quản lý ảnh |
| Tác giả | viết, đăng và bỏ vào thùng rác bài của mình, nhập Markdown, tải ảnh lên và xoá ảnh của mình |

Cũng ở màn hình đó, quản trị viên đổi vai trò, tạo link đặt lại mật khẩu (còn hạn 1 giờ), đăng xuất một người khỏi mọi thiết bị, hoặc khoá tài khoản (tài khoản chỉ bị khoá chứ không bị xoá, để bài cũ vẫn giữ tên tác giả). Quản trị viên cuối cùng không bao giờ bị hạ vai trò hay bị khoá. Ai cũng có thể liên kết một tài khoản Google trong Cài đặt › Tài khoản để đăng nhập bằng nó từ trang đăng nhập; đăng nhập Google không bao giờ tự tạo tài khoản, và quản trị viên có thể gỡ liên kết Google của người khác (người đó vẫn còn mật khẩu). Mọi thay đổi trong admin, mọi lần đăng nhập và các lệnh tài khoản của `fpost` đều được ghi vào nhật ký thao tác: quản trị viên xem ở mục Nhật ký thao tác trên menu, lọc theo loại (chỉ lỗi, đăng nhập, bài viết, …) và theo người.

### Trang Giới thiệu

Ở **Blog › Giới thiệu**, quản trị viên tạo một trang về tác giả blog tại `/about`. Tải lên một file Markdown, một trang HTML, một thư mục hoặc file `.zip`, hoặc viết trực tiếp trong trình soạn bài; lần tải lên sau thay nội dung cũ, và trang HTML giữ nguyên thiết kế riêng. Trang mới tạo là bản nháp. Khi đã đăng, trang có trên menu của blog, và không bao giờ nằm trong danh sách bài, tìm kiếm, tag hay RSS.

Theme tải lên cũng hiện trang này, nhưng chỉ có mục trên menu khi theme dùng `nav.about` ([themes](docs/themes.md#5-context-variables)).

### Portfolio

Mục **Portfolio** trên menu quản trị giữ một trang, nằm ở `/portfolio` của blog hoặc trên domain riêng như `me.example.com`: CV, hồ sơ cá nhân, bộ sưu tập sản phẩm. Tải lên một file HTML, một thư mục hoặc file `.zip`, như với bài HTML. Trang chiếm trọn cửa sổ và giữ nguyên thiết kế riêng, không theo theme của blog; muốn đổi giao diện hay nội dung thì tải file khác lên. Trang mới là bản nháp, và không bao giờ nằm trong danh sách bài, tìm kiếm, tag hay RSS. Trong admin chỉ quản trị viên thấy mục này.

- **Địa chỉ của trang.** Với `DEPLOY_MODE=single` hoặc `local`, trang nằm ở `/portfolio` của blog và không phải cài gì thêm. Với `split`, trang cần domain riêng như các phần khác: chưa có thì tải lên và xem trước được, chưa đăng được. `single` cũng đặt được domain riêng, khi đó `/portfolio` dẫn sang domain ấy. Đặt `PORTFOLIO_HOST` trong `.env`, hoặc chạy `fpostctl config portfolio me.example.com`, rồi trỏ bản ghi DNS của domain về server. Caddy đi kèm tự lấy chứng chỉ; nếu dùng reverse proxy khác, bạn tự thêm domain vào proxy đó ([operations](docs/operations.md#a-domain-for-the-portfolio)). Cài đặt › Hệ thống trong admin hiển thị địa chỉ, không đổi được ở đó.
- **PDF.** Thêm một file PDF (tối đa 10 MB) thì thanh mỏng phía trên trang có nút tải file về, với chữ do bạn đặt (để trống thì là "Tải CV (PDF)"). Khi nội dung trang đổi sau lúc tải PDF lên, admin nhắc bạn kiểm tra lại PDF.
- **Liên kết với blog.** Hai công tắc: link từ trang sang blog, và mục của trang trên menu blog. Theme tải lên hiện mục này khi có dùng `nav.portfolio`.

## Triển khai lên server

Trên một máy chủ Linux (x86_64 hoặc aarch64), chỉ cần một lệnh, chạy trong terminal của máy chủ (ví dụ sau khi đăng nhập bằng `ssh`):

```bash
curl -fsSL https://github.com/featherpost/fpostctl/raw/main/install.sh | sudo sh
```

Trước khi chạy, bạn cần:

- một máy chủ có địa chỉ công khai, đã mở cổng 80 và 443;
- một tên miền có bản ghi A trỏ về máy chủ đó; nếu dùng ba tên miền (Tùy chỉnh) thì mỗi tên cần một bản ghi. Bản ghi nào chưa có, `init` sẽ hiện nội dung cần tạo và chờ đến khi có.

Lệnh này cài [`fpostctl`](#triển-khai-bằng-fpostctl) rồi chạy `fpostctl init`: hỏi ngôn ngữ (tiếng Việt hoặc tiếng Anh), đề nghị cài Docker nếu máy chưa có, sau đó hỏi bạn muốn cài kiểu nào:

- **Nhanh:** một tên miền (chế độ `single`), HTTPS tự động nhờ Caddy đi kèm. Chỉ hỏi tên miền và email của bạn.
- **Tùy chỉnh:** ba tên miền (chế độ `split`) hoặc một, reverse proxy của riêng bạn, mạng Docker và các thiết lập khác.

Cuối cùng bạn nhận một link dùng một lần để tạo tài khoản quản trị.

### Các chế độ triển khai

Có 3 chế độ triển khai, chọn bằng biến `DEPLOY_MODE`:

| Chế độ | Domain | Mức cách ly | Khi nào dùng |
|--------|--------|-------------|--------------|
| `split` | `blog.`, `admin.`, `pages.` | đầy đủ, 3 origin riêng | bạn quản lý được DNS của domain |
| `single` | 1 domain (`/admin`, `/p/`) | bài HTML chạy trong CSP sandbox; trang admin dùng chung địa chỉ với blog | bạn chỉ có 1 tên miền |
| `local` | bất kỳ (HTTP) | bài HTML chạy trong CSP sandbox như `single`; không có TLS, chỉ để thử | localhost hoặc mạng LAN |

`single` đơn giản nhất, cũng là kiểu được cài khi chọn **Nhanh**; `split` an toàn hơn. Bạn có thể bắt đầu với một tên miền, sau này chuyển sang ba bằng `fpostctl change-host`.

Ở chế độ `single`, chỉ có lớp sandbox đó tách bài HTML khỏi trang admin. Chế độ `split` cho blog, trang admin và bài HTML mỗi phần một địa chỉ riêng nên an toàn hơn. Theme tải lên không được chứa JavaScript, ở mọi chế độ.

### Cài thủ công

Khi không dùng lệnh một dòng ở trên, máy đã có sẵn Docker và plugin Compose:

```bash
mkdir featherpost && cd featherpost
# chép deploy/docker-compose.yml, deploy/Caddyfile.split (hoặc .single) và deploy/.env.example vào đây
cp .env.example .env && nano .env      # điền DEPLOY_MODE, domain, SESSION_SECRET, ACME_EMAIL, DATA_PATH
                                       # và FEATHERPOST_VERSION=0.4.0-rc.13 (tag 0.4 chỉ có khi v0.4.0 phát hành)
                                       # chế độ single: thêm CADDYFILE=./Caddyfile.single
sudo mkdir -p /srv/featherpost/data && sudo chown -R 65532:65532 /srv/featherpost/data
docker compose up -d
docker compose logs featherpost | grep setup   # link /admin/setup?token=… dùng một lần
```

`SESSION_SECRET` bắt buộc ở chế độ `split` và `single`, dài ít nhất 32 byte; tạo bằng `openssl rand -hex 32`.

Caddy tự lấy chứng chỉ HTTPS. Nếu đã có Nginx, Traefik hoặc Cloudflare Tunnel, dùng `deploy/docker-compose.no-proxy.yml` và đọc phần cấu hình proxy ở đầu file (header chuyển tiếp, và body tới 110 MB: Nginx mặc định chỉ nhận 1 MB).

Reverse proxy chạy ở một máy khác? Thêm IP private của app vào `ports` trong `docker-compose.no-proxy.yml` (chú thích trong file nói cách làm và cách chỉ cho máy proxy vào port đó), hoặc với `fpostctl` thì trả lời câu hỏi lúc `init` hay chạy `fpostctl config publish 10.0.0.5:3000`. Sau đó đặt `TRUSTED_PROXIES` là IP của proxy: nếu không, mọi máy trong mạng private đó gọi thẳng được app và tự đặt địa chỉ client mà phần khóa đăng nhập dựa vào. Chặn port cho riêng máy proxy, và mã hóa chặng này (ví dụ WireGuard) nếu mạng private không chỉ của riêng bạn: mật khẩu và cookie phiên đi qua bằng HTTP thường.

### Triển khai bằng fpostctl

`fpostctl` làm giúp các bước trên, và về sau chăm sóc blog: nâng cấp (có snapshot, lỗi thì tự quay về bản cũ) và đổi địa chỉ. Lệnh một dòng đã cài sẵn nó; bạn cũng có thể tải từ [trang release của fpostctl](https://github.com/featherpost/fpostctl/releases) rồi tự chạy `fpostctl init`. Lệnh một dòng cài blog bằng quyền root, trong `/srv/featherpost`, nên trên máy chủ hãy chạy các lệnh sau với `sudo`:

```bash
sudo fpostctl status
sudo fpostctl update                # snapshot, pull, khởi động lại, chờ healthy; lỗi thì tự quay về
sudo fpostctl change-host           # đổi tên miền, hoặc chuyển giữa một và ba tên miền
ssh -t me@blog.example.com sudo fpostctl status   # chạy từ máy của bạn
```

Trên Fedora và các hệ cùng họ, `sudo` có thể không tìm trong `/usr/local/bin`: khi đó dùng `sudo /usr/local/bin/fpostctl`. `fpostctl --host <user@server>` cũng chạy lệnh từ máy của bạn (cả hai máy đều cài `fpostctl`), nhưng không dùng `sudo` trên máy chủ: với cách cài này nó cần đăng nhập SSH bằng root, mà nhiều máy chủ cloud không cho phép.

Khi dùng Caddy đi kèm, `change-host` chuyển hướng các link cũ sang địa chỉ mới (mã 302, nên hãy giữ bản ghi DNS cũ); khi dùng reverse proxy của riêng bạn, lệnh liệt kê các chuyển hướng để bạn tự thêm. Lệnh trả mọi thứ về như trước nếu blog không trả lời. Có hai giới hạn: chuyển từ ba tên miền về một mà lấy tên miền cũ của bài HTML làm tên chính thì link cũ đến các bài HTML ở tên đó sẽ hỏng; đổi chỗ hai tên rồi đổi lại thì mất phần chuyển hướng của lần đổi đầu. Nếu `fpostctl` của bạn chưa có lệnh `change-host`, chạy `sudo fpostctl upgrade` trước.

`init` cần chạy trong terminal; nếu dừng giữa chừng, chạy lại `sudo fpostctl init` để làm tiếp. Blog chỉ ngừng trong lúc chép database để làm snapshot. Mọi lệnh có trong [README của fpostctl](https://github.com/featherpost/fpostctl#readme) (tiếng Anh).

Danh sách đầy đủ các biến cấu hình (tiếng Anh): [Configuration](README.md#configuration).

## CLI

```
fpost serve         # chạy blog (mặc định)
fpost migrate       # áp dụng migration cho database rồi thoát
fpost healthcheck   # thoát với mã 0 nếu blog trên máy đang chạy tốt (Docker dùng lệnh này)
fpost create-admin --username you [--name "Tên của bạn"]
                    # tạo tài khoản đầu tiên (quản trị viên), hoặc đặt lại mật khẩu của một
                    # tài khoản có sẵn và đăng xuất mọi phiên của nó; mật khẩu đọc từ stdin.
                    # Người khác vào blog bằng link mời (Thành viên)
fpost theme check <thư-mục|zip> [--json] [--strict]   # kiểm tra như khi tải theme lên admin; mã 0 đạt, 1 bị từ chối, 2 sai cú pháp
fpost restore [--list] [--snapshot STAMP] [--check] [--force] [--from drive|s3] [--file PATH]
                    # khôi phục blog từ một bản sao lưu hoặc bản export; mã 0 xong, 1 bị từ chối hoặc lỗi, 2 sai cú pháp
```

Trong Docker: `docker compose exec featherpost fpost create-admin --username you`, rồi gõ mật khẩu ở dòng `Password:` (không hiện ra màn hình). Trong script thì truyền mật khẩu qua pipe: `printf '%s\n' "$PASSWORD" | docker compose exec -T featherpost fpost create-admin --username you`.

Trước khi áp dụng migration cho một database đã có, Featherpost lưu một bản sao vào `$DATA_DIR/backups/`.

`fpost theme check` không cần cấu hình hay database nên chạy được cả từ image (từ v0.2): `docker run --rm -v "$PWD/my-theme:/theme:ro" ghcr.io/featherpost/featherpost:0.4.0-rc.13 theme check /theme`.

## Đăng nhập Google và Drive

**Client OAuth của Google.** Đăng nhập bằng Google (và vì thế cả việc mời người) và nơi sao lưu Google Drive dùng chung một client. Bạn tự tạo client này, mất khoảng năm phút và không tốn phí. Chỉ cần bật Drive API nếu bạn sao lưu lên Drive:

1. Trong [Google Cloud console](https://console.cloud.google.com/), tạo một project. Nếu sẽ sao lưu lên Drive, bật **Google Drive API** cho project đó.
2. Cấu hình màn hình đồng ý OAuth (user type External) bằng tài khoản sở hữu Drive. Đăng nhập chỉ xin quyền `openid email profile`.
3. **Xuất bản ứng dụng: đặt trạng thái "In production".** Nếu để ở "Testing", Google thu hồi quyền truy cập Drive sau 7 ngày nên sao lưu bắt đầu lỗi (admin sẽ hiện cảnh báo), và chỉ những test user trong danh sách mới đăng nhập được.
4. Tạo credentials: OAuth client ID, loại **Web application**. Thêm các authorized redirect URI `https://<ADMIN_HOST của bạn>/admin/auth/google/callback` (đăng nhập và lời mời), `https://<ADMIN_HOST của bạn>/admin/settings/backup/drive/callback` (Drive) và `http://localhost` (dùng cho `fpost restore` trên máy mới). Ở chế độ `single`, `<ADMIN_HOST của bạn>` là host công khai duy nhất.
5. Đặt client ID và secret vào `.env` dưới tên `GOOGLE_CLIENT_ID` và `GOOGLE_CLIENT_SECRET`, khởi động lại, rồi kết nối Drive trong Cài đặt › Backup nếu dùng. Với `DEPLOY_MODE=local`, đăng nhập Google và kết nối Drive chỉ chạy khi mở admin bằng host loopback (`localhost`, `127.0.0.1` hoặc `[::1]`; bản thân Google chỉ chấp nhận redirect `http` về `localhost` và `127.0.0.1`). Ngoài trường hợp đó, cần một `ADMIN_HOST` chạy `https`.

Refresh token của Drive được lưu trong `DATA_DIR/secrets/drive.json` (chỉ ứng dụng đọc được), không nằm trong cơ sở dữ liệu.

## Sao lưu và chuyển máy chủ

Sao lưu tự động lên Google Drive hoặc S3 được đặt trong Cài đặt › Backup; đặt `BACKUP_PASSPHRASE` để mã hóa. Nút "Tải bản export (.zip)" ở trang Lưu trữ tải về một bản sao đầy đủ của blog (cần nhập lại mật khẩu).

Để chuyển sang máy chủ mới: cài Featherpost với cùng file `.env` và thư mục dữ liệu trống, chép file `.zip` vào thư mục dữ liệu, rồi chạy `docker compose run --rm -it featherpost restore --file /data/<tên file>` trước khi khởi động blog.

File `.zip` phải đọc được bởi uid 65532 (`sudo chown 65532:65532 <file>`); xoá nó khỏi thư mục dữ liệu khi blog đã chạy lại, vì bản không mã hoá chứa hash mật khẩu.

**Nâng cấp và quay về bản cũ.** Ghim phiên bản trong `.env` (`FEATHERPOST_VERSION=0.4`) thay vì `latest`; trước khi có v0.4.0 chính thức, dùng tag đầy đủ của bản phát hành thử (`0.4.0-rc.13`). Trước khi nâng cấp, đọc [CHANGELOG](CHANGELOG.md) và ghi lại phiên bản đang chạy (`/healthz` cho biết). Đổi `FEATHERPOST_VERSION`, rồi `docker compose pull featherpost && docker compose up -d`. Khi bản mới đổi database, nó lưu bản cũ thành `backups/pre-migrate-<từ>-to-<đến>-<thời điểm>.db` trong thư mục dữ liệu (mỗi lần nâng cấp một bản, giữ 3 bản mới nhất; ổ đĩa không đủ chỗ cho bản sao thì việc nâng cấp dừng lại); image cũ không mở được database đã bị bản mới đổi. Muốn quay về: dừng blog (`docker compose stop featherpost`), dời `featherpost.db`, `featherpost.db-wal`, `featherpost.db-shm` sang một thư mục khác, chép bản `pre-migrate-*` mới nhất thành `featherpost.db`, `chown 65532:65532`, đặt lại `FEATHERPOST_VERSION` cũ rồi `docker compose up -d`. Các thay đổi sau khi nâng cấp sẽ mất. Chi tiết: [Upgrade and roll back](README.md#upgrade-and-roll-back).

Cách tạo client Google (dùng chung cho đăng nhập và Drive): xem [Đăng nhập Google và Drive](#đăng-nhập-google-và-drive). Chi tiết (tiếng Anh): [Backups](README.md#backups), [Download a full copy](README.md#download-a-full-copy), [Move the blog to another server](README.md#move-the-blog-to-another-server).

## Bộ công cụ theme

Muốn tự làm theme? Bộ công cụ theme `fpost-theme` tạo theme mới từ một theme khởi đầu có chú thích, xem trước với bài viết mẫu ngay trong lúc sửa, kiểm tra như admin và đóng gói file zip để tải lên. Đây là một chương trình riêng, cài từ mã nguồn (bản dựng sẵn sẽ có sau):

```
cargo install --locked --path crates/fp-theme-kit
fpost-theme new <thư-mục> [--name N]   # thư mục theme mới từ theme khởi đầu
fpost-theme dev <thư-mục> [--bind A] [--lang en|vi]   # xem trước với dữ liệu mẫu tại http://127.0.0.1:4000/
fpost-theme check <thư-mục|zip> [--json] [--strict]
fpost-theme pack <thư-mục> [--out P] [--force]   # <name>-<version>.zip mà admin nhận
```

Muốn bắt đầu từ một theme có sẵn thì tải nó về ở Blog › Theme ("Tải .zip"; theme có sẵn tải về sẽ mang tên `default-copy`), giải nén rồi sửa thư mục đó.

Quy trình, các trang xem trước và lỗi thường gặp (tiếng Anh): [docs/theme-authoring.md](docs/theme-authoring.md). Quy ước của theme: [docs/themes.md](docs/themes.md).

## Cấu trúc mã nguồn

Một Cargo workspace: server là package gốc (`src/`, `tests/`, `migrations/`, `templates/`, `assets/`, `themes/default/`, JavaScript của admin trong `web/`), còn `crates/` chứa thư viện theme `fp-theme` và bộ công cụ theme `fp-theme-kit` (kèm theme khởi đầu). Tài liệu kỹ thuật nằm trong [docs/](docs/README.md).

## Lộ trình

- **v0.1**: trình cài đặt lần đầu, đăng nhập, soạn bài dạng rich text, blog công khai với theme mặc định, cả ba chế độ triển khai, admin tiếng Anh và tiếng Việt
- **v0.2**: tải theme lên và xem trước, bài HTML tĩnh, nhập Markdown/HTML (file, thư mục hoặc zip, kèm báo cáo và ảnh), bộ công cụ làm theme
- **v0.4** (gồm phần việc của v0.3; không có bản v0.3.0 riêng): ảnh và font, cảnh báo dung lượng, sao lưu (Google Drive, S3), tải bản export toàn bộ và `fpost restore --file` (khôi phục ngay trong admin sẽ có sau), nhiều tài khoản với ba vai trò và link mời, đăng nhập bằng Google, trang Giới thiệu có bản PDF tải về, tải theme dưới dạng zip, trang nhật ký thao tác cho quản trị viên, và lượt xem trang (blog tự đếm, xem theo ngày cho cả blog và từng bài)
- **Sau này**: nhập từ WordPress, Ghost, Hugo, theme của cộng đồng trong kho theme, và lời mời bằng mật khẩu xác nhận qua mã gửi email

## Đóng góp & giấy phép

Mời bạn đọc [CONTRIBUTING.md](CONTRIBUTING.md). Muốn báo lỗi bảo mật, xem [SECURITY.md](SECURITY.md).

Featherpost dùng giấy phép [GNU Affero General Public License phiên bản 3](LICENSE) (`AGPL-3.0-only`). Bạn được chạy, sửa và host cho người khác, kể cả thu phí; nếu chạy một bản đã sửa cho người khác dùng qua mạng thì phải cung cấp mã nguồn của bản đó cho họ, theo cùng giấy phép. Trang quản trị có link tới mã nguồn của bản đang chạy (trang đăng nhập, Cài đặt › Hệ thống); bản fork thì đổi `repository` trong `Cargo.toml` sang chỗ để mã nguồn của mình.

Giấy phép này áp dụng cho toàn bộ repo: server, lõi theme (`crates/fp-theme`), bộ công cụ theme (`crates/fp-theme-kit`), theme mặc định và theme mẫu. Theme làm từ theme mặc định hoặc theme mẫu là bản sửa đổi của chúng nên cũng theo AGPL; theme tự viết từ đầu thì dùng giấy phép nào cũng được.

Các bản đến v0.4.0-rc.5 đã phát hành theo MIT OR Apache-2.0 và vẫn giữ giấy phép đó.
