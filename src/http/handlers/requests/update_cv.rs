use laravel::db::Json;
use laravel::model::Fill;
use laravel::validation::InvalidInput;

use crate::models::{Certificate, Cv, Education, OnboardingStep, Project, SkillGroup, WorkExperience, WorkType};
use crate::support::rich_text::sanitize_rich_text;

#[laravel::input]
#[validate(authenticated)]
pub struct UpdateCv {
    #[validate(filled, max_length(255))]
    pub profile_name: Option<String>,
    #[validate(required, max_length(255))]
    pub full_name: String,
    #[validate(required, max_length(255))]
    pub role: String,
    #[validate(max_length(255))]
    pub location: Option<String>,
    #[validate(url("https"))]
    pub linkedin_url: Option<String>,
    #[validate(url("https"))]
    pub github_url: Option<String>,
    #[validate(max_length(10000))]
    pub summary: Option<String>,
    #[validate(max_items(20))]
    pub work_history: Vec<WorkExperienceInput>,
    #[validate(max_items(20))]
    pub skills: Vec<SkillGroupInput>,
    #[validate(max_items(20))]
    pub projects: Vec<ProjectInput>,
    #[validate(max_items(10))]
    pub education: Vec<EducationInput>,
    #[validate(max_items(20))]
    pub certificates: Vec<CertificateInput>,
    // Wizard hints for the first standalone profile save. The server
    // never trusts these alone: it re-checks the persisted checkpoint,
    // the session attempt nonce, and AI configuration itself.
    pub from_wizard: Option<bool>,
    pub expected_step: Option<OnboardingStep>,
    #[validate(max_length(128))]
    pub wizard_attempt: Option<String>,
    #[validate(max_length(32))]
    pub branch: Option<String>,
}

#[derive(Fill)]
#[fills(Cv)]
pub struct CvFields {
    pub(crate) profile_name: String,
    pub(crate) full_name: String,
    pub(crate) role: String,
    pub(crate) location: String,
    pub(crate) linkedin_url: String,
    pub(crate) github_url: String,
    pub(crate) summary: String,
    pub(crate) work_history: Json<Vec<WorkExperience>>,
    pub(crate) skills: Json<Vec<SkillGroup>>,
    pub(crate) projects: Json<Vec<Project>>,
    pub(crate) education: Json<Vec<Education>>,
    pub(crate) certificates: Json<Vec<Certificate>>,
}

impl UpdateCv {
    pub fn into_fields(self, current_name: &str) -> laravel::Result<CvFields> {
        self.finish(current_name, false)
    }

    pub fn into_create_fields(self) -> laravel::Result<CvFields> {
        self.finish("", true)
    }

    fn finish(self, current_name: &str, required: bool) -> laravel::Result<CvFields> {
        let mut errors = InvalidInput::new();
        let profile_name = match &self.profile_name {
            Some(name) => {
                let trimmed = name.trim().to_owned();
                if trimmed.is_empty() {
                    errors.add("profile_name", "Profile name is required.");
                } else if trimmed.chars().count() > 255 {
                    errors.add("profile_name", "Profile name must be at most 255 characters.");
                }
                trimmed
            }
            None if required => {
                errors.add("profile_name", "Profile name is required.");
                String::new()
            }
            None => current_name.to_owned(),
        };
        for (index, job) in self.work_history.iter().enumerate() {
            if job.end_date.as_ref().is_some_and(|end| end < &job.start_date) {
                errors.add(
                    format!("work_history.{index}.end_date"),
                    "End date must not precede start date.",
                );
            }
        }
        for (index, entry) in self.education.iter().enumerate() {
            // Compare only known precision when either date is a year.
            let len = entry.start_date.len().min(entry.end_date.len());
            if entry.end_date[..len] < entry.start_date[..len] {
                errors.add(
                    format!("education.{index}.end_date"),
                    "End date must not precede start date.",
                );
            }
        }
        if !errors.is_empty() {
            return Err(errors.into());
        }

        Ok(CvFields {
            profile_name,
            full_name: self.full_name,
            role: self.role,
            location: self.location.unwrap_or_default(),
            linkedin_url: self.linkedin_url.unwrap_or_default(),
            github_url: self.github_url.unwrap_or_default(),
            summary: sanitize_rich_text(self.summary.as_deref().unwrap_or_default()),
            work_history: Json(self.work_history.into_iter().map(WorkExperience::from).collect()),
            skills: Json(self.skills.into_iter().map(SkillGroup::from).collect()),
            projects: Json(self.projects.into_iter().map(Project::from).collect()),
            education: Json(self.education.into_iter().map(Education::from).collect()),
            certificates: Json(self.certificates.into_iter().map(Certificate::from).collect()),
        })
    }
}

#[laravel::input]
pub struct WorkExperienceInput {
    #[validate(required, max_length(255))]
    company: String,
    #[validate(url("https"))]
    company_url: Option<String>,
    #[validate(required, max_length(255))]
    position: String,
    #[validate(max_length(500))]
    tagline: Option<String>,
    #[validate(max_length(255))]
    location: Option<String>,
    work_type: Option<WorkType>,
    #[validate(required, regex(r"\A[0-9]{4}-(0[1-9]|1[0-2])\z"))]
    start_date: String,
    #[validate(regex(r"\A[0-9]{4}-(0[1-9]|1[0-2])\z"))]
    end_date: Option<String>,
    #[validate(max_items(30), each(max_length(1000)))]
    bullets: Vec<String>,
}

#[laravel::input]
pub struct SkillGroupInput {
    #[validate(required, max_length(255))]
    title: String,
    #[validate(max_items(50), each(max_length(255)))]
    items: Vec<String>,
}

#[laravel::input]
pub struct ProjectInput {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(url("https"))]
    url: Option<String>,
    #[validate(required, max_length(2000))]
    description: String,
}

#[laravel::input]
pub struct EducationInput {
    #[validate(required, max_length(255))]
    institution: String,
    #[validate(max_length(255))]
    location: Option<String>,
    #[validate(required, regex(r"\A[0-9]{4}(?:-(0[1-9]|1[0-2]))?\z"))]
    start_date: String,
    #[validate(required, regex(r"\A[0-9]{4}(?:-(0[1-9]|1[0-2]))?\z"))]
    end_date: String,
    #[validate(max_length(1000))]
    description: Option<String>,
}

#[laravel::input]
pub struct CertificateInput {
    #[validate(required, max_length(255))]
    name: String,
    #[validate(url("https"))]
    url: Option<String>,
}

impl From<WorkExperienceInput> for WorkExperience {
    fn from(input: WorkExperienceInput) -> Self {
        Self {
            company: input.company,
            company_url: input.company_url.unwrap_or_default(),
            position: input.position,
            tagline: input.tagline.unwrap_or_default(),
            location: input.location.unwrap_or_default(),
            work_type: input.work_type.unwrap_or_default(),
            start_date: input.start_date,
            end_date: input.end_date,
            bullets: input.bullets.iter().map(|bullet| sanitize_rich_text(bullet)).collect(),
        }
    }
}

impl From<SkillGroupInput> for SkillGroup {
    fn from(input: SkillGroupInput) -> Self {
        Self {
            title: input.title,
            items: input.items,
        }
    }
}

impl From<ProjectInput> for Project {
    fn from(input: ProjectInput) -> Self {
        Self {
            name: input.name,
            url: input.url.unwrap_or_default(),
            description: input.description,
        }
    }
}

impl From<EducationInput> for Education {
    fn from(input: EducationInput) -> Self {
        Self {
            institution: input.institution,
            location: input.location.unwrap_or_default(),
            start_date: input.start_date,
            end_date: input.end_date,
            description: input.description.unwrap_or_default(),
        }
    }
}

impl From<CertificateInput> for Certificate {
    fn from(input: CertificateInput) -> Self {
        Self {
            name: input.name,
            url: input.url.unwrap_or_default(),
        }
    }
}

fn optional(value: &str) -> Option<String> {
    (!value.is_empty()).then(|| value.to_owned())
}

impl From<&WorkExperience> for WorkExperienceInput {
    fn from(work: &WorkExperience) -> Self {
        Self {
            company: work.company.clone(),
            company_url: optional(&work.company_url),
            position: work.position.clone(),
            tagline: optional(&work.tagline),
            location: optional(&work.location),
            work_type: Some(work.work_type.clone()),
            start_date: work.start_date.clone(),
            end_date: work.end_date.clone(),
            bullets: work.bullets.clone(),
        }
    }
}

impl From<&SkillGroup> for SkillGroupInput {
    fn from(group: &SkillGroup) -> Self {
        Self {
            title: group.title.clone(),
            items: group.items.clone(),
        }
    }
}

impl From<&Project> for ProjectInput {
    fn from(project: &Project) -> Self {
        Self {
            name: project.name.clone(),
            url: optional(&project.url),
            description: project.description.clone(),
        }
    }
}

impl From<&Education> for EducationInput {
    fn from(education: &Education) -> Self {
        Self {
            institution: education.institution.clone(),
            location: optional(&education.location),
            start_date: education.start_date.clone(),
            end_date: education.end_date.clone(),
            description: optional(&education.description),
        }
    }
}

impl From<&Certificate> for CertificateInput {
    fn from(certificate: &Certificate) -> Self {
        Self {
            name: certificate.name.clone(),
            url: optional(&certificate.url),
        }
    }
}
