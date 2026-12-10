//! 候選窗的呈現訊息型別。
//!
//! 原本由 `ht-ui` crate 提供；候選窗改成 DLL 內 [`crate::ui_window::LocalWindow`]
//! 自繪後，只保留 TSF 實際用到的型別與常數，不再有獨立行程或 named pipe。

/// 候選的一列。`id` 供選字回傳，`note` 是低調附註，`key` 是鍵標。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UiCandidate {
    pub id: i64,
    pub text: String,
    /// 低調附註（模糊音近音為「近音 ㄓ」）；沒有附註時為空字串。
    pub note: String,
    /// 鍵標：核心給的選字鍵（1、q、;）；`Some("")` 不畫。
    pub key: Option<String>,
}

/// 要畫在候選窗上的呈現訊息：畫什麼、畫在哪。不含文件文字。
#[derive(Clone, Debug, Default)]
pub struct UiMessage {
    /// false：隱藏候選窗（其餘欄位忽略）。
    pub show: bool,
    /// 游標的螢幕座標矩形（實體像素）。
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
    pub candidates: Vec<UiCandidate>,
    /// 反白的候選在 candidates 裡的索引。
    pub highlight: i64,
    /// 1 起算的頁碼與總頁數。
    pub page: i64,
    pub pages: i64,
    pub columns: usize,
    /// 選單分頁列上方的標題；沒有選單時空字串。
    pub menu_title: String,
    /// 選單分頁名稱，順序即顯示順序；沒有選單時空陣列。
    pub menu_tabs: Vec<String>,
    /// 目前選單分頁索引，從 0 起算。
    pub menu_tab: usize,
    /// Tab 補全提示（一般為後半；同音替換時為「原文 → 完整詞」）。
    pub suggestion: String,
    /// 同一宿主 TSF 執行緒的訊息視窗；滑鼠選字要把 WM_SELECT_CANDIDATE 送回這裡。
    pub target: u64,
    pub revision: u32,
}

/// UI → TSF：wParam 是畫面版本（revision），lParam 是候選 ID；不傳文字或指標。
pub const WM_SELECT_CANDIDATE: u32 = 0x8000 + 55;
