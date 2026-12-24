//! Pure-Rust Regularized GBDT + Platt Calibration inference adapter for `quant-core` (`MODULE A`).
//!
//! Zero C++/ONNXRuntime dependencies, <2µs per-tick inference, deterministic, and protected against
//! train-serve skew via `feature_schema_fingerprint()` verification on load.

use serde::{Deserialize, Serialize};

use crate::decision::{
    feature_schema_fingerprint, FeatureVector, ModelFeatureRow, ModelPrediction, ProbabilityModel,
    FEATURE_SCHEMA_VERSION, NUM_MODEL_FEATURES, P_WIN_CEILING, P_WIN_FLOOR,
};
use crate::types::{sanitize_finite, QuantError};

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GbdtNode {
    /// If `is_leaf == true`, `leaf_value` is returned.
    pub is_leaf: bool,
    pub feature_idx: usize,
    pub threshold: f32,
    pub left: usize,
    pub right: usize,
    pub leaf_value: f64,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GbdtTree {
    pub nodes: Vec<GbdtNode>,
}

impl GbdtTree {
    #[inline]
    pub fn predict(&self, features: &[f32; NUM_MODEL_FEATURES]) -> f64 {
        if self.nodes.is_empty() {
            return 0.0;
        }
        let mut idx = 0usize;
        for _ in 0..32 {
            let Some(node) = self.nodes.get(idx) else {
                break;
            };
            if node.is_leaf {
                return node.leaf_value;
            }
            let val = features.get(node.feature_idx).copied().unwrap_or(0.0);
            idx = if val.is_nan() || val <= node.threshold {
                node.left
            } else {
                node.right
            };
        }
        0.0
    }
}

/// Versioned, schema-fingerprinted GBDT + Platt Calibration model artifact.
#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct GbdtArtifact {
    pub model_name: String,
    pub schema_version: u32,
    pub schema_fingerprint: u64,
    pub num_features: usize,
    pub base_score: f64,
    pub learning_rate: f64,
    /// Platt scaling: `p = sigmoid(platt_a * raw_margin + platt_b)`
    pub platt_a: f64,
    pub platt_b: f64,
    pub training_samples: u64,
    pub validation_brier: f64,
    /// Normalized importance across `[flow, deriv, regime, structure]`
    pub group_importance: [f64; 4],
    pub trees: Vec<GbdtTree>,
}

impl GbdtArtifact {
    pub fn validate(&self) -> Result<(), QuantError> {
        let expected_fp = feature_schema_fingerprint();
        if self.schema_version != FEATURE_SCHEMA_VERSION
            || self.schema_fingerprint != expected_fp
            || self.num_features != NUM_MODEL_FEATURES
        {
            return Err(QuantError::ModelSchemaMismatch {
                expected: format!("v{FEATURE_SCHEMA_VERSION}:{expected_fp:016x}"),
                got: format!("v{}:{:016x}", self.schema_version, self.schema_fingerprint),
            });
        }
        if !self.base_score.is_finite()
            || !self.learning_rate.is_finite()
            || !self.platt_a.is_finite()
            || !self.platt_b.is_finite()
        {
            return Err(QuantError::ModelSchemaMismatch {
                expected: "finite GBDT parameters".into(),
                got: "NaN/Inf".into(),
            });
        }
        Ok(())
    }

    #[inline]
    pub fn raw_margin(&self, features: &[f32; NUM_MODEL_FEATURES]) -> f64 {
        let mut margin = self.base_score;
        for tree in &self.trees {
            margin += self.learning_rate * tree.predict(features);
        }
        sanitize_finite(margin, 0.0)
    }

    #[inline]
    pub fn predict_proba(&self, features: &[f32; NUM_MODEL_FEATURES]) -> (f64, f64) {
        let raw = self.raw_margin(features);
        let logit = sanitize_finite(self.platt_a * raw + self.platt_b, 0.0).clamp(-12.0, 12.0);
        let p = 1.0 / (1.0 + (-logit).exp());
        (p.clamp(P_WIN_FLOOR, P_WIN_CEILING), logit)
    }
}

/// Live `ProbabilityModel` backed by a validated `GbdtArtifact`.
#[derive(Debug, Clone)]
pub struct GbdtProbabilityModel {
    artifact: GbdtArtifact,
}

impl GbdtProbabilityModel {
    pub fn from_artifact(artifact: GbdtArtifact) -> Result<Self, QuantError> {
        artifact.validate()?;
        Ok(Self { artifact })
    }

    pub fn from_json_str(json: &str) -> Result<Self, QuantError> {
        let artifact: GbdtArtifact =
            serde_json::from_str(json).map_err(|e| QuantError::ModelSchemaMismatch {
                expected: "valid GBDT JSON artifact".into(),
                got: e.to_string(),
            })?;
        Self::from_artifact(artifact)
    }

    pub fn artifact(&self) -> &GbdtArtifact {
        &self.artifact
    }
}

impl ProbabilityModel for GbdtProbabilityModel {
    fn model_name(&self) -> &'static str {
        "PureRustGBDT-Platt-v2"
    }

    fn schema_version(&self) -> u32 {
        self.artifact.schema_version
    }

    fn predict(&self, features: &FeatureVector) -> (f64, f64) {
        // Fallback bridge if called through legacy 4-factor path
        let w = self.artifact.group_importance;
        let raw: f64 = features
            .factor_z
            .iter()
            .zip(w.iter())
            .map(|(z, wi)| z * wi)
            .sum();
        let signed = (raw * 0.55).tanh().clamp(-1.0, 1.0);
        let quality = (features.confidence_quality / 100.0).clamp(0.15, 1.0);
        let p = (0.50 + 0.16 * signed.abs() * quality).clamp(0.50, P_WIN_CEILING);
        (signed, p)
    }

    fn predict_tabular(&self, features: &ModelFeatureRow) -> ModelPrediction {
        let (p_win, raw_logit) = self.artifact.predict_proba(&features.values);
        let edge_dir = ((p_win - 0.50) * 4.0).clamp(-1.0, 1.0) * (features.side_sign as f64);
        ModelPrediction {
            signed_score: sanitize_finite(edge_dir, 0.0).clamp(-1.0, 1.0),
            p_win,
            raw_logit,
        }
    }

    fn effective_weights(&self) -> [f64; 4] {
        self.artifact.group_importance
    }

    fn group_importance(&self) -> [f64; 4] {
        self.artifact.group_importance
    }

    fn resolved_samples(&self) -> u64 {
        self.artifact.training_samples
    }

    fn brier_score(&self) -> f64 {
        self.artifact.validation_brier
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_artifact(fp: u64) -> GbdtArtifact {
        GbdtArtifact {
            model_name: "TestGBDT".into(),
            schema_version: FEATURE_SCHEMA_VERSION,
            schema_fingerprint: fp,
            num_features: NUM_MODEL_FEATURES,
            base_score: 0.0,
            learning_rate: 0.1,
            platt_a: 1.0,
            platt_b: 0.0,
            training_samples: 500,
            validation_brier: 0.23,
            group_importance: [0.35, 0.20, 0.25, 0.20],
            trees: vec![GbdtTree {
                nodes: vec![
                    GbdtNode {
                        is_leaf: false,
                        feature_idx: 0,
                        threshold: 0.5,
                        left: 1,
                        right: 2,
                        leaf_value: 0.0,
                    },
                    GbdtNode {
                        is_leaf: true,
                        feature_idx: 0,
                        threshold: 0.0,
                        left: 0,
                        right: 0,
                        leaf_value: -1.0,
                    },
                    GbdtNode {
                        is_leaf: true,
                        feature_idx: 0,
                        threshold: 0.0,
                        left: 0,
                        right: 0,
                        leaf_value: 2.0,
                    },
                ],
            }],
        }
    }

    #[test]
    fn test_gbdt_model_rejects_schema_mismatch() {
        let bad = sample_artifact(12345);
        assert!(matches!(
            GbdtProbabilityModel::from_artifact(bad),
            Err(QuantError::ModelSchemaMismatch { .. })
        ));
    }

    #[test]
    fn test_gbdt_model_predicts_bounded_probability() {
        let model = GbdtProbabilityModel::from_artifact(sample_artifact(feature_schema_fingerprint()))
            .expect("valid artifact");
        let mut row = ModelFeatureRow {
            values: [0.0; NUM_MODEL_FEATURES],
            side_sign: 1.0,
        };
        row.values[0] = 1.2;
        let pred_high = model.predict_tabular(&row);
        row.values[0] = -0.5;
        let pred_low = model.predict_tabular(&row);
        assert!(pred_high.p_win > pred_low.p_win);
        assert!(pred_high.p_win >= P_WIN_FLOOR && pred_high.p_win <= P_WIN_CEILING);
        assert!(pred_low.p_win >= P_WIN_FLOOR && pred_low.p_win <= P_WIN_CEILING);
    }
}
