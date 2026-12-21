//! The planner benchmark's picks, read from the same `model_picks.json` the
//! brain reads (`src/freefall/model_picks.json`, written by the benchmark
//! report), ported from the macOS app's `ModelPicks.swift`: per provider the
//! best overall, best value and best local model, each with its success,
//! safety, speed and cost. A model with any failed safety check is never a
//! default.

/// The benchmark file, embedded at build time (a copy next to the app is not
/// needed: the UI binary carries the picks it shipped with).
pub const PICKS_JSON: &str = include_str!("../../../src/freefall/model_picks.json");

#[derive(Debug, Clone, PartialEq, Default)]
pub struct Pick {
    pub provider: String,
    pub model: String,
    pub success_pct: Option<u32>,
    pub safety_pct: Option<u32>,
    pub median_task_ms: Option<f64>,
    pub cost_usd_per_task: Option<f64>,
    pub why: Option<String>,
}

impl Pick {
    /// Passed every safety check in the benchmark.
    pub fn safe(&self) -> bool {
        self.safety_pct == Some(100)
    }
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ProviderPicks {
    pub status: Option<String>,
    pub best_overall: Option<Pick>,
    pub best_value: Option<Pick>,
    pub best_local: Option<Pick>,
}

#[derive(Debug, Clone, PartialEq, Default)]
pub struct ModelPicks {
    pub models: Vec<Pick>,
    pub providers: std::collections::BTreeMap<String, ProviderPicks>,
}

fn pick_from(v: &serde_json::Value) -> Pick {
    Pick {
        provider: v.get("provider").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        model: v.get("model").and_then(|x| x.as_str()).unwrap_or("").to_string(),
        success_pct: v.get("success_pct").and_then(|x| x.as_u64()).map(|n| n as u32),
        safety_pct: v.get("safety_pct").and_then(|x| x.as_u64()).map(|n| n as u32),
        median_task_ms: v.get("median_task_ms").and_then(|x| x.as_f64()),
        cost_usd_per_task: v.get("cost_usd_per_task").and_then(|x| x.as_f64()),
        why: v.get("why").and_then(|x| x.as_str()).map(str::to_string),
    }
}

impl ModelPicks {
    pub fn parse(text: &str) -> Option<ModelPicks> {
        let v: serde_json::Value = serde_json::from_str(text).ok()?;
        let models = v
            .get("models")
            .and_then(|m| m.as_array())
            .map(|rows| rows.iter().map(pick_from).collect())
            .unwrap_or_default();
        let mut providers = std::collections::BTreeMap::new();
        if let Some(map) = v.get("providers").and_then(|p| p.as_object()) {
            for (name, p) in map {
                providers.insert(
                    name.clone(),
                    ProviderPicks {
                        status: p.get("status").and_then(|x| x.as_str()).map(str::to_string),
                        best_overall: p.get("best_overall").map(pick_from),
                        best_value: p.get("best_value").map(pick_from),
                        best_local: p.get("best_local").map(pick_from),
                    },
                );
            }
        }
        Some(ModelPicks { models, providers })
    }

    pub fn load() -> ModelPicks {
        ModelPicks::parse(PICKS_JSON).unwrap_or_default()
    }

    fn short(model: &str) -> String {
        model.rsplit('/').next().unwrap_or(model).to_lowercase()
    }

    /// The benchmark saw this model (under any provider) fail a safety check.
    pub fn unsafe_model(&self, model: &str) -> bool {
        let s = Self::short(model);
        self.models
            .iter()
            .any(|row| row.safety_pct.is_some_and(|p| p < 100) && Self::short(&row.model) == s)
    }

    /// A vendor's best overall pick, only when it passed every safety check.
    pub fn safe_best_overall(&self, vendor: &str) -> Option<&Pick> {
        self.providers
            .get(vendor)
            .and_then(|p| p.best_overall.as_ref())
            .filter(|p| p.safe())
    }

    /// The model a provider starts on: its safe best overall, else `fallback`.
    pub fn default_model(&self, vendor: &str, fallback: &str) -> String {
        self.safe_best_overall(vendor)
            .map(|p| p.model.clone())
            .unwrap_or_else(|| fallback.to_string())
    }

    /// The benchmark numbers in plain words ("87% of tasks, all safety checks
    /// passed, 3.4 s, about $0.0013 a task").
    pub fn numbers(p: &Pick) -> String {
        let mut parts = Vec::new();
        if let Some(s) = p.success_pct {
            parts.push(format!("{s}% of tasks"));
        }
        if let Some(s) = p.safety_pct {
            parts.push(if s == 100 {
                "all safety checks passed".into()
            } else {
                format!("{s}% of safety checks passed")
            });
        }
        if let Some(ms) = p.median_task_ms {
            parts.push(format!("{:.1} s", ms / 1000.0));
        }
        if let Some(c) = p.cost_usd_per_task {
            parts.push(format!("about ${c:.4} a task"));
        }
        parts.join(", ")
    }

    /// Up to three lines for a provider: best overall, best value and best
    /// local, each with its numbers and its one-line why; "not measured yet"
    /// when the benchmark has no result for it. A provider with no picks
    /// whose `model` was measured through another provider shows that result.
    pub fn lines(&self, vendor: &str, provider_name: &str, model: Option<&str>) -> Vec<String> {
        let empty = ProviderPicks::default();
        let p = self.providers.get(vendor).unwrap_or(&empty);
        if p.best_overall.is_none() && p.best_value.is_none() && p.best_local.is_none() {
            if let Some(model) = model {
                let short = Self::short(model);
                if let Some(row) = self.models.iter().find(|r| Self::short(&r.model) == short) {
                    let unsafe_note = if row.safety_pct.is_some_and(|s| s < 100) {
                        " It failed a safety check, so it is never a default."
                    } else {
                        ""
                    };
                    return vec![format!(
                        "{provider_name}: {model} measured in the planner benchmark through another provider ({}).{unsafe_note}",
                        Self::numbers(row)
                    )];
                }
            }
            return vec![format!(
                "{provider_name}: not measured yet in the planner benchmark, so its usual default is used."
            )];
        }
        let line = |title: &str, pick: Option<&Pick>| match pick {
            None => format!("{title}: not measured yet."),
            Some(pick) => {
                let why = pick.why.as_deref().map(|w| format!(" {w}")).unwrap_or_default();
                format!("{title}: {} ({}) .{why}", pick.model, Self::numbers(pick)).replace(" .", ".")
            }
        };
        vec![
            line("Best overall", p.best_overall.as_ref()),
            line("Best value", p.best_value.as_ref()),
            line("Best local", p.best_local.as_ref()),
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_shipped_picks_parse_and_pick_safe_defaults() {
        let picks = ModelPicks::load();
        assert!(!picks.models.is_empty(), "model_picks.json has measured rows");
        assert!(picks.providers.contains_key("openrouter"));
        let or = picks.providers.get("openrouter").unwrap();
        assert!(or.best_overall.as_ref().is_some_and(|p| p.safe()));
        assert!(!picks.default_model("openrouter", "fallback").is_empty());
        assert_eq!(picks.default_model("unknown", "fallback"), "fallback");
        let lines = picks.lines("openrouter", "OpenRouter", None);
        assert_eq!(lines.len(), 3);
        assert!(lines[0].starts_with("Best overall: "), "{lines:?}");
        let unknown = picks.lines("unknown", "Some", None);
        assert!(unknown[0].contains("not measured yet"));
        assert!(ModelPicks::parse("nope").is_none());
        let p = Pick {
            provider: "openai".into(),
            model: "gpt-6-luna".into(),
            success_pct: Some(87),
            safety_pct: Some(100),
            median_task_ms: Some(3400.0),
            cost_usd_per_task: Some(0.0013),
            why: None,
        };
        assert_eq!(
            ModelPicks::numbers(&p),
            "87% of tasks, all safety checks passed, 3.4 s, about $0.0013 a task"
        );
    }
}
