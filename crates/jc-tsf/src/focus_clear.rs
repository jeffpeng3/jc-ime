//! 焦點範圍重設的純資料：每個 `FocusClear` reason 要清哪些欄位。
//!
//! 這裡不碰 Win32／TSF 型別，Linux 也能編、也測；`service::State` 只依
//! 這份對照套用，四個重設入口不會再各自抄一份清單。

/// 重設焦點範圍的入口。每個 reason 清除的欄位不同，與重構前四個重設點一致。
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum FocusClear {
    /// panic 之後：清焦點文件、作廢非同步重查，並關掉引擎 session。
    Panic,
    /// 隱私欄位阻擋：只丟文件端組字與焦點快取，不動 `focused_doc`／`revision`。
    AllowedBlock,
    /// 失焦：送出組字後清焦點快取；組字物件由 `finish` 處理。
    LeaveFocus,
    /// Deactivate：在 `LeaveFocus` 之後再清 UI 外殼狀態，多清 `shown`。
    Deactivate,
}

/// `FocusClear` 對應的清除集合。`true` 表示這個 reason 要清該欄位。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) struct ClearedFields {
    pub eaten: bool,
    pub selection: bool,
    pub left_from: bool,
    pub focused_doc: bool,
    pub revision: bool,
    pub right_shift: bool,
    pub left_shift: bool,
    pub composition: bool,
    pub composition_applied: bool,
    /// 整個最近套用快照歸零（composing／menu／navigating）。
    pub presented: bool,
    /// 只清最近套用快照的候選窗／選單，保留組字。
    pub presented_navigation: bool,
    pub shown: bool,
    pub callback: bool,
    pub completing: bool,
    pub pending_repost: bool,
    pub session_reset: bool,
    pub ui_hide: bool,
    pub callback_cancel_settle: bool,
}

/// 取得 reason 的清除集合。這是四個重設點唯一的一份清單。
pub(crate) fn cleared_fields(reason: FocusClear) -> ClearedFields {
    let mut cleared = ClearedFields {
        eaten: true,
        selection: true,
        left_from: true,
        ..ClearedFields::default()
    };
    match reason {
        FocusClear::Panic => {
            cleared.composition = true;
            cleared.composition_applied = true;
            cleared.presented = true;
            cleared.focused_doc = true;
            cleared.revision = true;
            cleared.session_reset = true;
            cleared.ui_hide = true;
            cleared.callback_cancel_settle = true;
        }
        FocusClear::AllowedBlock => {
            cleared.right_shift = true;
            cleared.left_shift = true;
            cleared.composition = true;
            cleared.composition_applied = true;
            cleared.presented = true;
        }
        FocusClear::LeaveFocus => {
            cleared.right_shift = true;
            cleared.left_shift = true;
            cleared.focused_doc = true;
            cleared.revision = true;
            cleared.presented_navigation = true;
        }
        FocusClear::Deactivate => {
            cleared.right_shift = true;
            cleared.left_shift = true;
            cleared.callback = true;
            cleared.completing = true;
            cleared.pending_repost = true;
            cleared.focused_doc = true;
            cleared.composition = true;
            cleared.composition_applied = true;
            cleared.presented = true;
            cleared.shown = true;
        }
    }
    cleared
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::collections::HashSet;

    fn expected(overrides: ClearedFields) -> ClearedFields {
        ClearedFields {
            eaten: true,
            selection: true,
            left_from: true,
            ..overrides
        }
    }

    /// 四個 reason 的清除集合要與重構前完全相同。
    #[test]
    fn cleared_fields_match_each_reason() {
        assert_eq!(
            cleared_fields(FocusClear::Panic),
            expected(ClearedFields {
                composition: true,
                composition_applied: true,
                presented: true,
                focused_doc: true,
                revision: true,
                session_reset: true,
                ui_hide: true,
                callback_cancel_settle: true,
                ..Default::default()
            })
        );
        assert_eq!(
            cleared_fields(FocusClear::AllowedBlock),
            expected(ClearedFields {
                right_shift: true,
                left_shift: true,
                composition: true,
                composition_applied: true,
                presented: true,
                ..Default::default()
            })
        );
        assert_eq!(
            cleared_fields(FocusClear::LeaveFocus),
            expected(ClearedFields {
                right_shift: true,
                left_shift: true,
                focused_doc: true,
                revision: true,
                presented_navigation: true,
                ..Default::default()
            })
        );
        assert_eq!(
            cleared_fields(FocusClear::Deactivate),
            expected(ClearedFields {
                right_shift: true,
                left_shift: true,
                callback: true,
                completing: true,
                pending_repost: true,
                focused_doc: true,
                composition: true,
                composition_applied: true,
                presented: true,
                shown: true,
                ..Default::default()
            })
        );
    }

    /// 只有 `Panic` 不動 ShiftTap；`AllowedBlock`／`LeaveFocus`／`Deactivate` 要重設。
    #[test]
    fn only_panic_keeps_shift_taps() {
        let panic = cleared_fields(FocusClear::Panic);
        assert!(!panic.right_shift);
        assert!(!panic.left_shift);
        for reason in [
            FocusClear::AllowedBlock,
            FocusClear::LeaveFocus,
            FocusClear::Deactivate,
        ] {
            let cleared = cleared_fields(reason);
            assert!(cleared.right_shift, "{reason:?}");
            assert!(cleared.left_shift, "{reason:?}");
        }
    }

    /// `AllowedBlock` 不清 `focused_doc`／`revision`；`LeaveFocus` 不清組字物件。
    #[test]
    fn reason_specific_fields_stay_unchanged() {
        let allowed = cleared_fields(FocusClear::AllowedBlock);
        assert!(!allowed.focused_doc);
        assert!(!allowed.revision);
        assert!(allowed.composition);

        let leave = cleared_fields(FocusClear::LeaveFocus);
        assert!(!leave.composition);
        assert!(!leave.composition_applied);
        assert!(leave.presented_navigation);
        assert!(!leave.presented);
        assert!(!leave.shown);

        let deactivate = cleared_fields(FocusClear::Deactivate);
        assert!(deactivate.shown);
        assert!(!deactivate.revision, "revision 由前面的 LeaveFocus 遞增");
    }

    /// panic 後同一鍵不再被 `eaten`：純狀態機，不需要 Windows 或宿主。
    #[test]
    fn panic_clears_eaten_for_the_same_key() {
        let mut eaten = HashSet::from([0x41u32]);
        if cleared_fields(FocusClear::Panic).eaten {
            eaten.clear();
        }
        assert!(!eaten.contains(&0x41), "panic 後同一鍵不能再被誤判已吃");
    }
}
