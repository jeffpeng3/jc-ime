//! 候選窗呈現失敗的重試上限與軟體繪製退回。
//!
//! D2D／DComp 裝置遺失（`D2DERR_RECREATE_TARGET`、顯示驅動重啟、遠端桌面切換）
//! 之後重建可能一直失敗。外殼只在連續失敗 [`MAX_CONSECUTIVE_FAILURES`] 次後停止
//! 重建 D2D，改用軟體繪製；成功一次就把計數歸零。純狀態，Linux 也編、也測。

/// 連續失敗幾次後退回軟體繪製。
pub const MAX_CONSECUTIVE_FAILURES: u32 = 3;

/// 呈現路徑：先用 GPU（D2D／DComp），連續失敗後固定在軟體（GDI）。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum RenderMode {
    /// D2D＋DirectComposition。
    #[default]
    Gpu,
    /// 退回 GDI 繪製；不再嘗試重建 GPU 資源。
    Software,
}

/// 連續失敗計數；離開 [`RenderMode::Gpu`] 之後不再回頭。
#[derive(Clone, Copy, Debug, Default)]
pub struct RenderRetry {
    consecutive: u32,
    mode: RenderMode,
}

impl RenderRetry {
    /// 記一次呈現失敗，回傳現在是否該退回軟體繪製。
    ///
    /// 已經在軟體模式時回 `false`：那是軟體繪製自己失敗，沒有下一條路可退。
    pub fn failed(&mut self) -> bool {
        if self.mode == RenderMode::Software {
            return false;
        }
        self.consecutive = self.consecutive.saturating_add(1);
        if self.consecutive >= MAX_CONSECUTIVE_FAILURES {
            self.mode = RenderMode::Software;
            return true;
        }
        false
    }

    /// 成功呈現一次：連續失敗計數歸零。
    pub fn succeeded(&mut self) {
        self.consecutive = 0;
    }

    /// 目前連續失敗次數。
    pub fn consecutive(&self) -> u32 {
        self.consecutive
    }

    /// 目前呈現路徑。
    pub fn mode(&self) -> RenderMode {
        self.mode
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn falls_back_after_three_consecutive_failures() {
        let mut retry = RenderRetry::default();
        assert!(!retry.failed(), "第 1 次失敗仍重建");
        assert!(!retry.failed(), "第 2 次失敗仍重建");
        assert!(retry.failed(), "第 3 次失敗退回軟體繪製");
        assert_eq!(retry.mode(), RenderMode::Software);
        assert_eq!(retry.consecutive(), MAX_CONSECUTIVE_FAILURES);
    }

    #[test]
    fn success_resets_the_counter() {
        let mut retry = RenderRetry::default();
        assert!(!retry.failed());
        assert!(!retry.failed());
        retry.succeeded();
        assert_eq!(retry.consecutive(), 0, "成功一次就歸零");
        assert!(!retry.failed());
        assert!(!retry.failed());
        assert!(retry.failed(), "重新累積到 3 次才退回");
    }

    #[test]
    fn software_mode_stays_and_reports_no_further_fallback() {
        let mut retry = RenderRetry::default();
        for _ in 0..MAX_CONSECUTIVE_FAILURES {
            retry.failed();
        }
        assert_eq!(retry.mode(), RenderMode::Software);
        retry.succeeded();
        assert_eq!(retry.mode(), RenderMode::Software, "退回後不回頭");
        assert!(!retry.failed(), "軟體繪製失敗沒有下一條路");
        assert_eq!(retry.mode(), RenderMode::Software);
    }
}
