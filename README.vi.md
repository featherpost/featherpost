# Featherpost 🪶

**Blog tự host, siêu nhẹ.** Chỉ cần 1 container và SQLite; có trang quản trị, đổi theme ngay trong admin, và đăng được bài HTML tĩnh như một kiểu bài chính thức.

[English](README.md)

> ⚠️ **Trạng thái: v0.1.0 (alpha).** Bản phát hành đầu tiên: trình soạn bài, bảng điều khiển quản trị, blog công khai với theme mặc định (tiếng Anh và tiếng Việt), tag, tìm kiếm, RSS, sitemap, hẹn giờ đăng và xem trước, cùng đóng gói Docker với ba chế độ triển khai. Tải theme lên, bài HTML tĩnh và nhập Markdown hoặc HTML (một file, một thư mục hoặc file zip, có báo cáo trước khi tạo bản nháp; ảnh được lưu lại và hiện đúng chỗ trong bài) đã có trên nhánh `main` cho v0.2. Đây là phần mềm alpha: chưa nên dùng cho các trang web quan trọng.

## Vì sao chọn Featherpost?

| | WordPress | Ghost | Static site generator | **Featherpost** |
|---|---|---|---|---|
| Thành phần chạy | PHP + MySQL | Node + MySQL | không (cần build) | **1 binary Rust + SQLite** |
| Trang quản trị | ✅ | ✅ | ❌ | ✅ |
| Đổi theme trong admin | ✅ | ✅ | ❌ | ✅ |
| Bài HTML tĩnh độc lập | phải xoay xở | phải xoay xở | ✅ | ✅ cô lập trên origin riêng |
| Phần cứng | 1 GB+ RAM | 1 GB+ RAM | gì cũng được | **VPS nhỏ, Raspberry Pi** |

## Chạy thử nhanh (trên máy cá nhân)

```bash
docker run --rm -p 3000:3000 -v featherpost-data:/data ghcr.io/featherpost/featherpost:0.1
# mở http://localhost:3000 và http://localhost:3000/admin
```

Hoặc chạy từ mã nguồn (Rust 1.100+):

```bash
npm --prefix web ci && npm --prefix web run build   # bundle trình soạn thảo; cần Node 24
cargo run
```

Chỉ cần Node 24 để build bundle trình soạn thảo; không có Node thì `cargo run` vẫn chạy (bản giả được nhúng và `cargo` in cảnh báo), nhưng trình soạn thảo sẽ không tải được.

### Lần chạy đầu tiên

Khi chưa có tài khoản nào, Featherpost in ra log một link dùng một lần:

```
first-run setup: open /admin/setup?token=… on the admin host
```

Mở link đó trên domain admin (chạy trên máy: `http://localhost:3000/admin/setup?token=…`) để tạo tài khoản quản trị và đặt tên site. Link hết hiệu lực khi đã có tài khoản. Muốn dùng dòng lệnh: `featherpost create-admin --email you@example.com` rồi nhập mật khẩu; lệnh này cũng dùng để đặt lại mật khẩu khi quên.

## Triển khai lên server

Có 3 chế độ triển khai, chọn bằng biến `DEPLOY_MODE`:

| Chế độ | Domain | Mức cách ly | Khi nào dùng |
|--------|--------|-------------|--------------|
| `split` *(khuyến nghị)* | `blog.`, `admin.`, `pages.` | đầy đủ, 3 origin riêng | bạn quản lý được DNS của domain |
| `single` | 1 domain (`/admin`, `/p/`) | bài HTML chạy trong CSP sandbox; tắt JS trong theme | bạn chỉ có 1 tên miền |
| `local` | bất kỳ (HTTP) | không có, chỉ để thử | localhost hoặc mạng LAN |

```bash
cp .env.example .env && nano .env      # điền DEPLOY_MODE, domain, SESSION_SECRET, ACME_EMAIL, DATA_PATH
sudo mkdir -p /srv/featherpost/data && sudo chown -R 65532:65532 /srv/featherpost/data
docker compose up -d
docker compose logs featherpost | grep setup   # link /admin/setup?token=… dùng một lần
```

`SESSION_SECRET` bắt buộc ở chế độ `split` và `single`, dài ít nhất 32 byte; tạo bằng `openssl rand -hex 32`.

Caddy tự lấy chứng chỉ HTTPS. Nếu đã có Nginx, Traefik hoặc Cloudflare Tunnel, dùng `deploy/docker-compose.no-proxy.yml`.

Danh sách biến cấu hình, các lệnh CLI và lộ trình: xem [README.md](README.md).

## Đóng góp & giấy phép

Mời bạn đọc [CONTRIBUTING.md](CONTRIBUTING.md). Muốn báo lỗi bảo mật, xem [SECURITY.md](SECURITY.md).

Dự án dùng giấy phép kép: [Apache-2.0](LICENSE-APACHE) hoặc [MIT](LICENSE-MIT), bạn được chọn một trong hai.
