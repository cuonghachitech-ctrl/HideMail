# Profiles: một danh tính cho mỗi tài khoản

Tài liệu này mô tả cách HideMail tách các tài khoản Gmail và Outlook ra khỏi
nhau, để Google và Microsoft không nối chúng lại thành "nhiều tài khoản của
một người" (multi-account).

## 1. Nguyên tắc

**Một Profile = một danh tính = một phiên đăng nhập.**

Một Profile gồm:

| Thành phần | Ý nghĩa |
|---|---|
| Tên, màu | Nhận ra profile trong app |
| Profile Hidemium | Trình duyệt chống phát hiện, có fingerprint riêng (hệ điều hành, trình duyệt, core, User-Agent), dùng để đăng nhập |
| Proxy | Địa chỉ IP mà cả trình duyệt Hidemium lẫn kết nối mail đi qua |
| Tài khoản | **Tối đa một** tài khoản Gmail, Outlook hoặc mail khác |

Quy tắc mà phần lõi (`hidemail-core`) bắt buộc:

1. **Một profile chỉ có một tài khoản.** Gán tài khoản thứ hai vào một profile
   sẽ bị từ chối. Profile cũ có nhiều tài khoản vẫn được giữ, nhưng màn Profiles
   cảnh báo và không cho thêm tài khoản nữa cho tới khi tách ra.
2. **Một profile Hidemium chỉ thuộc một Profile.** Hai Profile không được liên
   kết cùng một profile Hidemium.
3. **Đăng nhập, đăng nhập lại và mail đều đi qua cùng một danh tính:**
   - trang đăng nhập OAuth mở trong trình duyệt của profile Hidemium;
   - IMAP, SMTP và Gmail API đi qua proxy của profile;
   - các yêu cầu HTTP gửi User-Agent của profile.

4. **Không có profile Hidemium thì không đăng nhập.** App không bao giờ mở
   trang đăng nhập của một Profile trong trình duyệt của máy (Safari, Chrome):
   trình duyệt đó mang danh tính thật của máy Mac. Profile mới mặc định
   "Create a new one": khi lưu, app tạo profile Hidemium với fingerprint đã
   chọn. Bấm Gmail/Outlook trên một Profile chưa liên kết sẽ mở tab
   Fingerprint để tạo hoặc liên kết profile Hidemium trước.

Vì vậy, với Google, mỗi tài khoản luôn xuất hiện từ một máy (fingerprint) và một
IP (proxy) riêng, không dùng chung với tài khoản nào khác.

## 2. Proxy của một Profile

`ProfileProxy` có bốn loại:

| Loại | Nguồn | Mail đi qua |
|---|---|---|
| `App` | Proxy trong Settings → Network | Proxy chung của app (không tách IP, chỉ nên dùng thử) |
| `Own` | Proxy nhập tay, hoặc proxy lấy từ Proxy Manager của Hidemium | Proxy đó; app cũng gán nó cho profile Hidemium |
| `Hidemium` | Proxy đang gán trong profile Hidemium (proxy tĩnh, proxy có user/pass) | Proxy đó |
| `Rotating` | Gateway proxy xoay, kèm một mã phiên (session) riêng cho profile | Gateway với phiên "dính" (sticky) của profile; app gán đúng phiên đó cho profile Hidemium |

### 2.1 Proxy xoay (rotating)

Gói proxy dân cư xoay của Hidemium không cho app biết user/pass: chỉ trình duyệt
nhận được. Vì vậy app dùng **gateway** mà bạn dán một lần trong màn Profiles:

- loại (SOCKS5/HTTP), host, port, user, mật khẩu (lưu trong keychain);
- **mẫu phiên** (session format), mặc định `{user}-session-{session}`. Đổi mẫu
  theo cú pháp của nhà cung cấp, ví dụ Geonode dùng
  `{user}-session-{session}-lifetime-30`;
- ngày hết hạn của gói (tuỳ chọn), để app cảnh báo.

Mỗi Profile dùng proxy xoay có một mã phiên ngẫu nhiên. Nhà cung cấp giữ cùng
một IP cho cùng mã phiên, nên trình duyệt Hidemium và mail ra cùng một IP. Bấm
**New IP** sẽ đổi mã phiên: profile nhận IP mới, và app gán phiên mới cho
profile Hidemium.

## 3. Màn Profiles

Thanh điều hướng có thêm mục **Profiles**, cạnh Mail, Calendar, Files và
Contacts. Màn này thay cho phần Profile trước đây nằm trong Settings → Accounts.
Trong Settings → Accounts giờ chỉ còn một dòng dẫn sang màn Profiles.

Bố cục màn Profiles:

1. **Thanh trên:** nút New profile, nút Check all.
2. **Cảnh báo:** số profile có proxy chết, proxy sắp hết hạn (còn ≤ 3 ngày),
   proxy đã hết hạn, gói sắp hết dung lượng (còn < 10%), và profile có nhiều hơn
   một tài khoản.
3. **Gateway proxy xoay:** nhập hoặc sửa gateway.
4. **Danh sách profile:** mỗi dòng gồm:
   - màu và tên;
   - tài khoản (email và nhà cung cấp), hoặc nút thêm Gmail / Outlook / mail khác
     nếu profile chưa có tài khoản;
   - profile Hidemium đã liên kết;
   - proxy: loại, địa chỉ (không bao giờ hiện mật khẩu), mã phiên;
   - trạng thái: Live (kèm độ trễ), Dead (kèm lý do) hoặc Unchecked;
   - hạn dùng: ngày hết hạn và dung lượng còn lại;
   - các nút: Check, New IP (với proxy xoay), Replace, Edit, Delete.

Hộp thoại sửa profile (ba tab General, Fingerprint, Proxy) mở ngay trên màn
Profiles. Ở tab General, tài khoản là lựa chọn **một**, không phải danh sách
tích nhiều.

## 4. Theo dõi proxy

**Kiểm tra sống/chết (`check_profile_proxy`):**

- app kết nối qua proxy tới máy chủ mail của tài khoản: `imap.gmail.com:993`
  cho Gmail, `outlook.office365.com:993` cho Outlook, máy chủ IMAP của tài
  khoản cho mail khác;
- việc kiểm tra chạy khi mở màn Profiles (nếu lần trước đã quá 10 phút), khi bấm
  Check hoặc Check all, và sau khi đổi proxy;
- kết quả chỉ giữ trong bộ nhớ, không lưu vào đĩa.

**Hạn dùng:**

- *Proxy gói của Hidemium:* lấy từ chi tiết profile Hidemium (`proxy.status`,
  `proxy_config.expired_at`, dung lượng đã dùng và còn lại).
- *Gateway xoay:* lấy ngày hết hạn bạn đã nhập.

**Thay proxy chết:**

| Nút | Làm gì |
|---|---|
| New IP | Proxy xoay: đổi mã phiên |
| Replace | Lấy một proxy **LIVE** trong Proxy Manager của Hidemium mà chưa profile nào dùng, gán thành proxy `Own` cho profile và cho profile Hidemium, rồi kiểm tra lại |
| Edit | Mở tab Proxy để tự chọn proxy khác |

## 5. Luồng thêm tài khoản

1. Bấm New profile và đặt tên. Chọn hoặc tạo profile Hidemium, chọn proxy.
2. Bấm Gmail, Outlook hoặc Other mail.
3. App lưu profile, gán User-Agent và proxy của profile cho phiên thêm tài khoản,
   rồi mở trang đăng nhập trong trình duyệt Hidemium.
4. Sau khi đăng nhập xong, tài khoản tự vào profile. Profile đã có tài khoản thì
   không còn nút thêm nữa.

## 6. Bảo mật

- Mật khẩu proxy, gồm cả mật khẩu gateway, chỉ nằm trong keychain, không có
  trong file cài đặt, log hay giao diện.
- App gọi API của Hidemium qua `127.0.0.1:2222`, không qua proxy nào.
- Thông tin đăng nhập proxy lấy từ Proxy Manager của Hidemium chỉ được dùng để
  kết nối, không bao giờ hiện ra.

## 7. Mã nguồn

| Phần | Nơi |
|---|---|
| Mô hình (`MailProfile`, `ProfileProxy`, `RotatingGateway`) | `crates/hidemail-core/src/models.rs` |
| Quy tắc, proxy, kiểm tra | `crates/hidemail-core/src/network.rs`, `crates/hidemail-core/src/lib.rs` |
| API Hidemium | `crates/hidemail-core/src/hidemium.rs` |
| Màn Profiles | `ui/views/profiles-view.slint`, `src/profiles_view.rs` |
| Tab Fingerprint và Proxy | `ui/profile-identity.slint`, `src/profile_identity.rs` |
