use laravel::Enum;
use laravel::db;
use laravel::model::{BelongsTo, model};
use laravel::time::Timestamp;
use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::models::Pipeline;

#[model]
pub struct Cv {
    pub id: u64,
    pub cv_type: CvType,
    pub profile_name: String,
    pub base_cv_id: Option<u64>,
    pub full_name: String,
    pub role: String,
    pub location: String,
    pub linkedin_url: String,
    pub github_url: String,
    pub summary: String,
    pub work_history: db::Json<Vec<WorkExperience>>,
    pub skills: db::Json<Vec<SkillGroup>>,
    pub projects: db::Json<Vec<Project>>,
    pub education: db::Json<Vec<Education>>,
    pub certificates: db::Json<Vec<Certificate>>,
    #[default]
    pub status: i16,
    pub pipeline_id: Option<i64>,
    pub created_at: Timestamp,
    pub updated_at: Timestamp,
    #[belongs_to]
    pub pipeline: BelongsTo<Option<Pipeline>>,
}

impl Cv {
    pub const DISABLED: i16 = 0;
    pub const ACTIVE: i16 = 1;

    pub fn is_active(&self) -> bool {
        self.status == Self::ACTIVE
    }

    pub fn is_tailored(&self) -> bool {
        self.pipeline_id.is_some()
    }

    pub fn base_id(&self) -> Option<u64> {
        if self.is_tailored() {
            self.base_cv_id
        } else {
            Some(self.id)
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "snake_case")]
pub enum CvType {
    FullStackDeveloper,
    AiDeveloper,
    #[schemars(skip)]
    Custom,
}

impl CvType {
    pub const fn slug(self) -> &'static str {
        match self {
            Self::FullStackDeveloper => "full_stack_developer",
            Self::AiDeveloper => "ai_developer",
            Self::Custom => "custom",
        }
    }

    pub const fn label(self) -> &'static str {
        match self {
            Self::FullStackDeveloper => "Full Stack Developer",
            Self::AiDeveloper => "AI Developer",
            Self::Custom => "Custom",
        }
    }
}

impl std::str::FromStr for CvType {
    type Err = String;

    fn from_str(value: &str) -> Result<Self, Self::Err> {
        match value.trim().to_ascii_lowercase().replace([' ', '-'], "_").as_str() {
            "full_stack_developer" | "fullstack_developer" => Ok(Self::FullStackDeveloper),
            "ai_developer" => Ok(Self::AiDeveloper),
            "custom" => Ok(Self::Custom),
            _ => Err(format!("unknown CV type `{value}`")),
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct WorkExperience {
    pub company: String,
    pub company_url: String,
    pub position: String,
    pub tagline: String,
    pub location: String,
    #[serde(default)]
    pub work_type: WorkType,
    pub start_date: String,
    pub end_date: Option<String>,
    pub bullets: Vec<String>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize, Enum, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum WorkType {
    Remote,
    Onsite,
    Hybrid,
    #[default]
    Unspecified,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, JsonSchema)]
pub struct SkillGroup {
    pub title: String,
    pub items: Vec<String>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Project {
    pub name: String,
    pub url: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Education {
    pub institution: String,
    pub location: String,
    pub start_date: String,
    pub end_date: String,
    pub description: String,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Certificate {
    pub name: String,
    pub url: String,
}
