// Original Ace opening books fingerprint the exact board_matrix.rs source.
include!("board_matrix.rs");

impl BoardWinMatrix {
    pub(crate) fn model284() -> Result<std::sync::Arc<Self>, String> {
        use std::sync::{Arc, OnceLock};
        static BOARD: OnceLock<Result<Arc<BoardWinMatrix>, String>> = OnceLock::new();
        BOARD.get_or_init(|| {
            let bytes = include_bytes!("assets/model284-board-win-matrix.bin");
            if format!("{:x}", Sha256::digest(bytes)) !=
                "77ecde1e281b037184fe9cf035a0ba1ba9f3100e545f1f387748a11afacbe438" {
                return Err("28.4 board win matrix checksum mismatch".into());
            }
            Self::decode(bytes).map(Arc::new)
        }).clone()
    }
}
