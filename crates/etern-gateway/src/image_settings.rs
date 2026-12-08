use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct ImageGenerationSettings {
    /// When true, `generate_image`'s tool arguments control steps and CFG scale.
    pub model_decides: bool,
    pub steps: u32,
    pub cfg_scale: f32,
    /// Text always appended to the positive prompt, e.g. a LoRA activation tag.
    pub appended_text: String,
    /// SD sampler name ("Euler a", "DPM++ 2M", …); empty means the server's
    /// own last-used sampler wins.
    pub sampler: String,
    /// SD scheduler id ("karras", "exponential", …); empty means automatic.
    pub scheduler: String,
}

impl Default for ImageGenerationSettings {
    fn default() -> Self {
        Self {
            model_decides: true,
            steps: 20,
            cfg_scale: 7.0,
            appended_text: String::new(),
            sampler: String::new(),
            scheduler: String::new(),
        }
    }
}

impl ImageGenerationSettings {
    pub fn validate(&self) -> Result<(), String> {
        if !(1..=150).contains(&self.steps) {
            return Err("steps must be between 1 and 150".into());
        }
        if !self.cfg_scale.is_finite() || !(0.0..=30.0).contains(&self.cfg_scale) {
            return Err("cfg_scale must be between 0 and 30".into());
        }
        if !self.sampler.is_empty() && self.sampler.chars().count() > 64 {
            return Err("sampler must be 64 characters or fewer".into());
        }
        if !self.scheduler.is_empty() && self.scheduler.chars().count() > 64 {
            return Err("scheduler must be 64 characters or fewer".into());
        }
        if self.appended_text.chars().count() > 2000 {
            return Err("appended_text must be 2000 characters or fewer".into());
        }
        Ok(())
    }

    /// Applies user settings to one tool call without changing its other options.
    pub fn apply(&self, arguments: &Value) -> Value {
        let Some(source) = arguments.as_object() else {
            return arguments.clone();
        };
        let mut result = source.clone();

        if !self.model_decides {
            result.insert("steps".into(), json!(self.steps));
            result.insert("cfg_scale".into(), json!(self.cfg_scale));
        }

        // A fixed sampler/scheduler always wins over the model's guess; the
        // gateway's choice exists to keep output consistent, and an empty
        // string means "leave the server default alone".
        if !self.sampler.trim().is_empty() {
            result.insert("sampler".into(), json!(self.sampler.trim()));
        }
        if !self.scheduler.trim().is_empty() {
            result.insert("scheduler".into(), json!(self.scheduler.trim()));
        }

        let suffix = self.appended_text.trim();
        if !suffix.is_empty() {
            let prompt = result
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .trim_end();
            result.insert(
                "prompt".into(),
                json!(if prompt.is_empty() {
                    suffix.to_string()
                } else {
                    format!("{prompt} {suffix}")
                }),
            );
        }
        Value::Object(result)
    }
}

pub struct ImageSettingsStore {
    path: PathBuf,
    value: std::sync::RwLock<ImageGenerationSettings>,
}

impl ImageSettingsStore {
    pub fn open(tool_root: &Path) -> Result<Self, String> {
        std::fs::create_dir_all(tool_root)
            .map_err(|e| format!("cannot create image settings directory: {e}"))?;
        let path = tool_root.join("image-settings.json");
        let value = if path.exists() {
            let bytes =
                std::fs::read(&path).map_err(|e| format!("cannot read {}: {e}", path.display()))?;
            let settings: ImageGenerationSettings = serde_json::from_slice(&bytes)
                .map_err(|e| format!("invalid {}: {e}", path.display()))?;
            settings.validate()?;
            settings
        } else {
            ImageGenerationSettings::default()
        };
        Ok(Self {
            path,
            value: std::sync::RwLock::new(value),
        })
    }

    pub fn get(&self) -> Result<ImageGenerationSettings, String> {
        self.value
            .read()
            .map(|value| value.clone())
            .map_err(|_| "image settings lock poisoned".into())
    }

    pub fn set(&self, settings: ImageGenerationSettings) -> Result<(), String> {
        settings.validate()?;
        let mut current = self
            .value
            .write()
            .map_err(|_| "image settings lock poisoned".to_string())?;
        let bytes = serde_json::to_vec_pretty(&settings)
            .map_err(|e| format!("could not encode image settings: {e}"))?;
        let temp = self.path.with_extension("json.tmp");
        std::fs::write(&temp, bytes)
            .map_err(|e| format!("cannot write {}: {e}", temp.display()))?;
        std::fs::rename(&temp, &self.path)
            .map_err(|e| format!("cannot replace {}: {e}", self.path.display()))?;
        *current = settings;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn appends_activation_text_and_overrides_settings_when_fixed() {
        let settings = ImageGenerationSettings {
            model_decides: false,
            steps: 32,
            cfg_scale: 5.5,
            appended_text: " <lora:portrait:0.8> ".into(),
            ..ImageGenerationSettings::default()
        };
        let args = settings.apply(&json!({
            "prompt": "oil painting",
            "steps": 10,
            "cfg_scale": 2.0,
            "seed": 123
        }));
        assert_eq!(args["prompt"], "oil painting <lora:portrait:0.8>");
        assert_eq!(args["steps"], 32);
        assert_eq!(args["cfg_scale"], 5.5);
        assert_eq!(args["seed"], 123);
    }

    #[test]
    fn model_controlled_settings_are_preserved_but_suffix_is_still_appended() {
        let settings = ImageGenerationSettings {
            model_decides: true,
            appended_text: "<lora:style:1>".into(),
            ..ImageGenerationSettings::default()
        };
        let args = settings.apply(&json!({
            "prompt": "portrait",
            "steps": 40,
            "cfg_scale": 8.0
        }));
        assert_eq!(args["prompt"], "portrait <lora:style:1>");
        assert_eq!(args["steps"], 40);
        assert_eq!(args["cfg_scale"], 8.0);
    }

    #[test]
    fn fixed_sampler_and_scheduler_override_the_tools_guess() {
        let settings = ImageGenerationSettings {
            sampler: " DPM++ 2M ".into(),
            scheduler: "karras".into(),
            ..ImageGenerationSettings::default()
        };
        let args = settings.apply(&json!({
            "prompt": "portrait",
            "sampler": "Euler a",
            "scheduler": "normal"
        }));
        assert_eq!(args["sampler"], "DPM++ 2M");
        assert_eq!(args["scheduler"], "karras");
    }

    #[test]
    fn empty_sampler_and_scheduler_leave_the_server_default() {
        let settings = ImageGenerationSettings::default();
        let args = settings.apply(&json!({"prompt": "x"}));
        assert!(args.get("sampler").is_none());
        assert!(args.get("scheduler").is_none());
    }

    #[test]
    fn settings_are_validated_and_persisted() {
        let dir = std::env::temp_dir().join(format!(
            "etern-image-settings-test-{}",
            uuid::Uuid::now_v7()
        ));
        let store = ImageSettingsStore::open(&dir).unwrap();
        let settings = ImageGenerationSettings {
            appended_text: "<lora:tag:1>".into(),
            ..ImageGenerationSettings::default()
        };
        store.set(settings.clone()).unwrap();
        let updated = ImageGenerationSettings {
            model_decides: false,
            steps: 28,
            ..settings
        };
        store.set(updated.clone()).unwrap();
        assert_eq!(
            ImageSettingsStore::open(&dir).unwrap().get().unwrap(),
            updated
        );
        assert!(ImageGenerationSettings {
            steps: 0,
            ..updated
        }
        .validate()
        .is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
}
