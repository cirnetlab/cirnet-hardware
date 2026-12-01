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
