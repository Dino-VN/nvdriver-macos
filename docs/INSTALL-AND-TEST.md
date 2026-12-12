# Kiểm thử, đóng gói và khôi phục tệp trên macOS

Máy thử dùng macOS Tahoe x86_64, build `25G342`. RTX 2060 TU106 là card xuất hình duy nhất. Các lệnh dưới đây chỉ dựng gói và thử trên thư mục tạm. Việc cài lên máy thật, thay đổi cấu hình khởi động, kernel collection hoặc thử GPU cần được duyệt riêng theo [AGENTS.md](../AGENTS.md).

**Chưa xác nhận WindowServer chạy desktop bằng Metal.** [Nhật ký thử nghiệm](M5I-DESKTOP.md) ghi nhận ứng dụng riêng vẽ được trên GPU nhưng SkyLight chọn bộ tổng hợp hình ảnh bằng phần mềm. Firmware khi đó được nạp sau lúc SkyLight chọn chế độ. Chưa xác định được nguyên nhân.

## Dựng gói trên APFS

Chạy từ thư mục gốc dự án bằng Bash, Python 3 và bộ công cụ dựng của dự án. Nếu thiếu firmware, `bash tools/fetch-firmware.sh` tải và kiểm tra [ảnh TU10x](FIRMWARE.md) qua mạng. Khi đã có đủ phụ thuộc, có thể chạy `bash tools/verify-all.sh` để kiểm tra toàn bộ hoặc thêm `--quick` để bỏ qua các bài kiểm thử upstream của `core/`. Xem kết quả trong `$NVD_BUILD/verify-logs/`.

```sh
export NVD_BUILD="${NVD_BUILD:-$HOME/nvd-build}"
unset PKGROOT
bash package/stage.sh --require-firmware
bash package/stage.sh --early-firmware
```

| Tùy chọn | Thư mục mặc định | Nội dung |
| --- | --- | --- |
| `--require-firmware` | `$NVD_BUILD/pkgroot` | NVDCore thường, yêu cầu tệp firmware trong Resources. |
| `--early-firmware` | `$NVD_BUILD/early/pkgroot` | NVDCore riêng, thêm ảnh firmware nhúng vào tệp thực thi để có thể khởi động GSP sớm. |

`--no-build` dùng lại các tệp đã dựng. `PKGROOT` ghi đè thư mục đích. Gói trước được giữ trong thư mục bên cạnh có hậu tố `.previous.*`. Cả hai nhánh kiểm tra chữ ký và `SHA256SUMS`. Nhánh sớm còn xác nhận hai ký hiệu trong [NVDEarlyFirmware.s](../kernel/kext/NVDCore/NVDEarlyFirmware.s) và đúng một bản ảnh nhúng khớp với firmware đã kiểm tra SHA-256. Khả năng AuxKC tiếp nhận tệp lớn hơn và thời điểm GSP sẵn sàng vẫn cần kiểm chứng.

## Thử trên thư mục trống

Đoạn sau dừng ngay nếu không tạo được thư mục tạm. Cả hai script đều nhận đích tường minh. Không bỏ `--volume-root` vì mặc định là `/`.

```sh
(
    set -eu
    fixture="$(mktemp -d "$NVD_BUILD/preview.XXXXXX")"
    for pkg in "$NVD_BUILD/pkgroot" "$NVD_BUILD/early/pkgroot"; do
        bash package/install.sh --dry-run --pkgroot "$pkg" --volume-root "$fixture"
    done
    bash package/uninstall.sh --dry-run --volume-root "$fixture"
    rmdir "$fixture"
)
```

Trên `25G342`, mỗi gói đã thử có 18 mục SHA-256 và 5 bundle gồm NVDCore, NVDFramebuffer, NVDAccel, NVDAccel2 và NVDMetal. Hai công cụ đi kèm là `nvd-smi` và `nvd-fwload`. `rmdir` xác nhận thư mục tạm vẫn trống.

| Kiểm tra ngoại tuyến | Kết quả trên máy dựng |
| --- | --- |
| `python3 -B package/test_deploy.py -v` | 8/8 bài đạt, gồm khôi phục sau lỗi giữa chừng, kiểm tra bản sao lưu và phiên bản đích. Thao tác đổi chủ sở hữu được mô phỏng. |
| `bash package/test_stage.sh` | Đạt với cả hai gói, từ chối 4 trường hợp đầu vào không hợp lệ mà vẫn giữ gói trước. |
| `python3 -B tools/check-desktop.py --self-test` | Đạt với dữ liệu giả lập về PID WindowServer, thứ tự kích hoạt và chế độ dự phòng. |

## Phạm vi cài đặt và khôi phục

**Các script không tạo, thay thế hay khôi phục AuxKC.** Khi thiếu `--dry-run`, chúng từ chối ghi trừ khi có cả quyền root và `--skip-kmutil`. Tùy chọn này chỉ cho phép xử lý tệp. `--force` không bỏ qua bước kiểm tra nào. Script chỉ truy cập các thành phần của dự án theo danh sách cố định. Kết quả thử không xác nhận tình trạng xung đột driver, SIP, khả năng nạp plugin hay việc hệ thống sẽ sử dụng đúng kext.

- Trước khi thay đổi tệp, [deploy.py](../package/deploy.py) lưu bản sao riêng dưới `private/var/backups/nvdriver-macos-*` của volume đích. `snapshot.json` ghi mã băm, thư mục và các mục ban đầu vắng mặt. Giữ kín đường dẫn và nội dung bản sao lưu.
- Nếu lỗi trong lúc thay tệp, script cố hoàn tác. Nếu bị gián đoạn, giữ nguyên thư mục sao lưu đã in ra. Bản sao ở `before/`, các bản gốc đã thay thành công nằm trong `replaced/`.
- Gỡ bỏ bao gồm NVDAccel2. Tùy chọn `uninstall.sh --restore "$backup"` trên cùng volume kiểm tra và phục hồi đúng các mục đã lưu, kể cả việc loại bỏ mục vốn vắng mặt. Lần khôi phục tạo thêm bản sao trạng thái hiện tại. Cần Python 3 và quyền đọc bản sao riêng của tài khoản tạo ra nó. Không mặc định rằng môi trường Recovery có Python 3.
- Sau khi phục hồi tệp, kernel collection cũ vẫn có thể hoạt động. Trước một lần thử khởi động phải có phương án cứu hộ độc lập và bản AuxKC đã kiểm chứng, bao gồm việc bảo toàn các thành phần khác. Xem thêm [hướng dẫn đóng gói](../package/README.md).

## Giới hạn của đường desktop thử nghiệm

Bảng này mô tả điều kiện trong mã nguồn để đối chiếu bản dựng. Các script đóng gói không thay đổi boot-args.

| Thành phần | Điều kiện và giới hạn |
| --- | --- |
| [NVDCore](../kernel/kext/NVDCore/NVDCore.cpp) | Với `nvdbringup=9 nvddisp=1`, mặc định chờ nạp firmware thủ công để giữ hình GOP. Bản nhúng còn cần `nvdearlyfw=1` để nạp sớm. Tránh bật tùy chọn này trên TU106 vì đã gặp lỗi BAR1. `-nvdoff` vô hiệu hóa các thành phần NVD khi dò thiết bị. |
| [NVDFramebuffer](../kernel/kext/NVDFramebuffer/NVDFramebuffer.cpp) | `nvdfb=1` cho phép framebuffer hoạt động. `-nvdfboff` được ưu tiên. Display Pipe cần Stage 2. |
| [NVDAccel2](../kernel/kext/NVDAccel2/NVDAccel2.cpp) | Chỉ hỗ trợ build `25G342`. `nvdaccel2=1` cho phép driver hoạt động, `-nvdacceloff` vô hiệu hóa. Quảng bá plugin cần `nvdmetal2=1` và NVDCore cùng thiết bị PCI báo `NVDMetalReady`. `nvdaccel` và `nvdmetal` thuộc nhánh NVDAccel cũ. |
| [Display Pipe](IOACCEL2-PIPE.md) | Cần thêm `nvddisplaypipe=1`. Đường thử nghiệm sao chép bằng CPU một IOSurface BGRA8 toàn màn hình. Chưa có chuyển trang bằng phần cứng hay dấu thời gian quét thực. |

Để xác nhận desktop sau một lần khởi động được duyệt, cần đối chiếu đúng phiên bản kext đang chạy, plugin đã cài, SkyLight chọn Metal và kết nối của cùng PID WindowServer tới hàng đợi NVDAccel2. Cần quan sát thêm nhiều lần vẽ lại, chuyển cửa sổ và đổi chế độ hiển thị. Chỉ có thuộc tính quảng bá Metal hoặc bộ đếm khung hình chưa đủ để xác nhận hiển thị đúng và ổn định.
