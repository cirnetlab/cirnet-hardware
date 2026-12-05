# Dựng và khởi động

[English](../../en/guides/getting-started.md)

Đặt cirnet-contracts bên cạnh checkout này và chạy cargo build --locked --bin cirnet-hardware để dựng binary Rust. Dựng worker C++ từ cirnet-simulator. Đặt CIRNET_CONTRACTS_ROOT thành thư mục gốc Contracts, CIRNET_SIM_CPP_WORKER thành đường dẫn tuyệt đối của worker và CIRNET_SIM_CPP_WORKER_SHA256 thành mã SHA-256 của worker.

Chạy cirnet-hardware --listen 127.0.0.1:50051. Trên Unix có thể dùng socket cục bộ. Cấu hình Remote dùng cùng điểm cuối cục bộ. Xem [kiểm chứng](../contributing/verification.md) để chạy bộ hồi quy.

Để thực thi CircuitGraph 1.3 từ dự án native, đặt `CIRNET_SIM_NATIVE_BINDINGS`
thành đường dẫn tuyệt đối tới [tệp ánh xạ phiên bản 1](../../../tests/rpc/fixtures/native-model-bindings.json)
đã được người vận hành duyệt và đặt `CIRNET_SIM_NATIVE_BINDINGS_SHA256` thành
SHA-256 viết thường của tệp. Mỗi bản ghi ánh xạ biến thể linh kiện đã ghim sang
mô hình Simulator có sẵn. Đối tượng `ports` ánh xạ tên chân của mô hình sang ID cổng
trong tài liệu gốc. Giữ nguyên byte của tệp cùng các artifact trạm, worker và
danh mục đã chọn. Cả thực thi và xem trước đều dùng ánh xạ này để phân giải
các linh kiện trong tài liệu gốc.

## Bật chế độ thử nghiệm NHSPICE

Dùng bản dựng Hardware từ mã nguồn để chạy fixture 74HC08 giáo dục trên trạm
ảo. Chọn worker NHSPICE có hỗ trợ model, thư viện native đi kèm, `digital.cm`
và đúng phiên bản
[gói model giáo dục 1.0.0](https://github.com/cirnetlab/cirnet-models-library/tree/dcb23cf1f5577eec571693a6913f43e98c0da511/packages/nhspice-educational/1.0.0).
Lấy riêng các artifact này và dùng các giá trị SHA-256 đã được duyệt cho bộ
artifact được chọn.

Giữ `CIRNET_CONTRACTS_ROOT` và đặt các biến môi trường sau trước khi khởi động
Hardware bằng lệnh ở trên.

| Biến | Giá trị |
| --- | --- |
| `CIRNET_SIMULATION_BACKEND` | `nhspice-candidate` |
| `CIRNET_NHSPICE_WORKER` | Đường dẫn tuyệt đối tới tệp thực thi `nhspice-worker` đã chọn. |
| `CIRNET_NHSPICE_WORKER_SHA256` | SHA-256 của tệp thực thi. |
| `CIRNET_NHSPICE_NATIVE` | Đường dẫn tuyệt đối tới `ngspice.dll` trên Windows hoặc `libngspice.so.0` trên Linux, trong cùng thư mục với worker. |
| `CIRNET_NHSPICE_NATIVE_SHA256` | SHA-256 của thư viện. |
| `CIRNET_NHSPICE_MODELS` | Đường dẫn tuyệt đối tới thư mục gói model chứa `catalog.json`, `bindings.json` và `models/`. |
| `CIRNET_NHSPICE_CATALOG_SHA256` | SHA-256 viết thường của `catalog.json`. |
| `CIRNET_NHSPICE_BINDINGS_SHA256` | SHA-256 viết thường của `bindings.json`. |
| `CIRNET_NHSPICE_CODE_MODEL` | Đường dẫn tuyệt đối tới tệp `digital.cm` đã chọn. |
| `CIRNET_NHSPICE_CODE_MODEL_SHA256` | SHA-256 của code model. |

Chế độ thử nghiệm nhận đúng định danh HC08 giáo dục với đầu vào tĩnh, nguồn
5 V và nối đất được khai báo rõ trong fixture. Trạm ảo ghi đầu ra HC08 dưới dạng
sự kiện số NCAP1. Việc phân phối theo gói, cô lập ở cấp hệ điều hành cho môi
trường production và chọn model từ thư viện dự án vẫn đang chờ hoàn thiện. Để
quay lại đường chạy CNP mặc định, bỏ `CIRNET_SIMULATION_BACKEND` hoặc đặt giá trị
`cpp` và chọn worker C++ như hướng dẫn ở trên.
