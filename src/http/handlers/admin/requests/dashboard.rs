use laravel::time::{Timestamp, civil};

use crate::services::scan_map::ScanView;

#[laravel::query]
pub struct DashboardQuery {
    #[default]
    pub view: ScanView,
    pub date: Option<civil::Date>,
    pub from: Option<Timestamp>,
    pub to: Option<Timestamp>,
}
