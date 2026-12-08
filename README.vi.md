# Featherpost 🪶

**Blog tự host, siêu nhẹ.** Chỉ cần 1 container và SQLite; có trang quản trị, đổi theme ngay trong admin, và đăng được bài HTML tĩnh như một kiểu bài chính thức.

[English](README.md)

> ⚠️ **Trạng thái: pre-alpha (mốc M0).** Đã có khung server, định tuyến theo domain, database và đóng gói Docker. Phần soạn bài, theme và giao diện admin đang được phát triển. Chưa nên dùng cho production.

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
docker run --rm -p 3000:3000 -v featherpost-data:/data ghcr.io/featherpost/featherpost:latest
# mở http://localhost:3000 và http://localhost:3000/admin
```

Hoặc chạy từ mã nguồn (Rust 1.100+): `cargo run`

## Triển khai lên server

Có 3 chế độ triển khai, chọn bằng biến `DEPLOY_MODE`:

| Chế độ | Domain | Mức cách ly | Khi nào dùng |
|--------|--------|-------------|--------------|
| `split` *(khuyến nghị)* | `blog.`, `admin.`, `pages.` | đầy đủ, 3 origin riêng | bạn quản lý được DNS của domain |
| `single` | 1 domain (`/admin`, `/p/`) | bài HTML chạy trong CSP sandbox; tắt JS trong theme | bạn chỉ có 1 tên miền |
| `local` | bất kỳ (HTTP) | không có, chỉ để thử | localhost hoặc mạng LAN |

```bash
cp .env.example .env && nano .env      # điền DEPLOY_MODE, domain, ACME_EMAIL, DATA_PATH
sudo mkdir -p /srv/featherpost/data && sudo chown -R 65532:65532 /srv/featherpost/data
docker compose up -d
```

Caddy tự lấy chứng chỉ HTTPS. Nếu đã có Nginx, Traefik hoặc Cloudflare Tunnel, dùng `deploy/docker-compose.no-proxy.yml`.

Danh sách biến cấu hình, các lệnh CLI và lộ trình: xem [README.md](README.md).

## Đóng góp & giấy phép

Mời bạn đọc [CONTRIBUTING.md](CONTRIBUTING.md). Muốn báo lỗi bảo mật, xem [SECURITY.md](SECURITY.md).

Dự án dùng giấy phép kép: [Apache-2.0](LICENSE-APACHE) hoặc [MIT](LICENSE-MIT), bạn được chọn một trong hai.
