use std::collections::BTreeMap;

use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, Faker, HasMany, HasOne, IntoCreate, create, factory, model};
use laravel::time::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::{Pipeline, ScanSourceSettings, User};

#[model]
pub struct ScanSource {
    pub id: i64,
    pub user_id: u64,
    pub url: String,
    pub name: Option<String>,
    #[default]
    pub enabled: bool,
    #[default]
    pub scan_interval_seconds: i64,
    pub next_fetch_at: Option<Timestamp>,
    pub fetching_since: Option<Timestamp>,
    pub fetch_claim_token: Option<String>,
    pub kind: Option<SourceKind>,
    #[default]
    pub needs_browser: bool,
    pub mapping: Option<db::Json<SourceMapping>>,
    pub body_hash: Option<String>,
    pub favicon_path: Option<String>,
    pub favicon_type: Option<String>,
    pub favicon_attempted_at: Option<Timestamp>,
    pub last_fetched_at: Option<Timestamp>,
    pub last_error: Option<String>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,

    #[belongs_to]
    pub user: BelongsTo<User>,
    #[has_many(foreign_key = "source_id")]
    pub pipelines: HasMany<Pipeline>,
    #[has_one(foreign_key = "scan_source_id")]
    pub settings: HasOne<Option<ScanSourceSettings>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum SourceKind {
    Json,
    Xml,
    Html,
}

pub const CURRENT_MAPPING_VERSION: u32 = 2;
/// Mappings saved from the visual field picker: locked, never re-learned.
pub const PICKED_MAPPING_VERSION: u32 = 3;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SourceMapping {
    pub kind: SourceKind,
    pub list: String,
    pub fields: BTreeMap<MappingField, FieldMapping>,
    #[serde(default)]
    pub metadata: BTreeMap<String, FieldMapping>,
    #[serde(default)]
    pub version: u32,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct FieldMapping {
    pub select: String,
    #[serde(default)]
    pub attr: Option<String>,
    #[serde(default)]
    pub many: bool,
    /// 0-based index among same-selector matches inside one item (HTML only);
    /// picks the Nth repeated block, e.g. the second clamp wrapper.
    #[serde(default)]
    pub index: usize,
    /// HTML only: take one value per direct element child of the indexed
    /// container instead of the container's own text or attribute.
    #[serde(default)]
    #[schemars(skip)]
    pub children: bool,
    #[serde(default)]
    #[schemars(skip)]
    pub display: MetadataDisplay,
}

/// How a custom key's values are shown; standard fields always stay single values.
#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MetadataDisplay {
    #[default]
    Comma,
    Space,
    Pipe,
    Badges,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum MappingField {
    Title,
    Url,
    Company,
    Location,
    Description,
    EmploymentType,
    Salary,
    PostedAt,
    ApplyUrl,
}

#[factory(ScanSource)]
pub struct ScanSourceFactory;

impl ScanSourceFactory {
    fn definition(fake: &mut Faker) -> impl IntoCreate<ScanSource> {
        create!(ScanSource {
            user: User::factory(),
            url: fake.unique().url(),
            scan_interval_seconds: crate::support::scan_sources::DEFAULT_SCAN_INTERVAL_SECONDS,
        })
    }

    pub fn for_user(self, user: &User) -> Self {
        let user = user.clone();
        self.state(move |source, _| source.user(&user))
    }
}
