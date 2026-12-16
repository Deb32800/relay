//! Skills on disk: one `.relay` file per skill.

use anyhow::{Context, Result};
use relay_core::skill::Skill;
use std::path::{Path, PathBuf};

#[derive(Default, Clone)]
pub struct SkillStore {
    dir: Option<PathBuf>,
    skills: Vec<Skill>,
}

impl SkillStore {
    /// Load every `*.relay` file in `dir`; files that fail to parse are skipped with a warning.
    pub fn load(dir: &Path) -> Result<Self> {
        let mut skills = Vec::new();
        if dir.is_dir() {
            for entry in std::fs::read_dir(dir)? {
                let path = entry?.path();
                if path.extension().is_some_and(|e| e == "relay") {
                    let text = std::fs::read_to_string(&path)?;
                    match Skill::parse(&text) {
                        Ok(s) => skills.push(s),
                        Err(e) => tracing::warn!("skipping {}: {e}", path.display()),
                    }
                }
            }
        }
        skills.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Self { dir: Some(dir.to_path_buf()), skills })
    }

    pub fn from_skills(skills: Vec<Skill>) -> Self {
        Self { dir: None, skills }
    }

    pub fn get(&self, name: &str) -> Option<&Skill> {
        self.skills.iter().find(|s| s.name.eq_ignore_ascii_case(name))
    }

    pub fn signatures(&self) -> Vec<String> {
        self.skills.iter().map(Skill::signature).collect()
    }

    pub fn all(&self) -> &[Skill] {
        &self.skills
    }

    pub fn save(&mut self, skill: Skill) -> Result<PathBuf> {
        let dir = self.dir.clone().context("skill store has no folder")?;
        std::fs::create_dir_all(&dir)?;
        let file: String = skill
            .name
            .chars()
            .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' { c } else { '-' })
            .collect();
        let path = dir.join(format!("{file}.relay"));
        std::fs::write(&path, skill.render())?;
        self.skills.retain(|s| s.name != skill.name);
        self.skills.push(skill);
        Ok(path)
    }
}
