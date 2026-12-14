use laravel::db::Json;
use laravel::model::{BelongsTo, Faker, IntoCreate, create, factory, model};
use laravel::time::Timestamp;

use crate::models::ScanSource;

#[model]
pub struct ScanSourceSettings {
    pub id: i64,
    pub scan_source_id: i64,
    #[default]
    pub start_folded: bool,
    #[default]
    pub tags: Json<Vec<String>>,
    #[default]
    pub pinned_at: Option<Timestamp>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub scan_source: BelongsTo<ScanSource>,
}

#[factory(ScanSourceSettings)]
pub struct ScanSourceSettingsFactory;

impl ScanSourceSettingsFactory {
    fn definition(_fake: &mut Faker) -> impl IntoCreate<ScanSourceSettings> {
        create!(ScanSourceSettings {
            scan_source: ScanSource::factory(),
        })
    }

    pub fn for_source(self, source: &ScanSource) -> Self {
        let source = source.clone();
        self.state(move |settings, _| settings.scan_source(&source))
    }
}
