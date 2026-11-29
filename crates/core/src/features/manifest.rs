//! The list of model inputs, with enough text to tell when any of them changed.

/// One model input: what it is called, which revision of its formula this is, and the
/// data windows it reads.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureSpec {
    pub name: String,
    /// Bumped by hand whenever the formula of this feature changes.
    pub version: u32,
    pub inputs: String,
}

/// Every feature in column order plus the configuration they were built with.
///
/// The content hash is SHA-256 of [`FeatureManifest::canonical`]; `core` has no
/// dependencies, so the hashing lives with the caller (`sim::dataset::manifest_hash`).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FeatureManifest {
    pub config: String,
    pub specs: Vec<FeatureSpec>,
}

impl FeatureManifest {
    /// Stable text form: configuration lines, then `name|version|inputs` per feature.
    pub fn canonical(&self) -> String {
        let mut text = format!("{}\n", self.config);
        for s in &self.specs {
            text.push_str(&format!("{}|{}|{}\n", s.name, s.version, s.inputs));
        }
        text
    }

    pub fn names(&self) -> impl Iterator<Item = &str> {
        self.specs.iter().map(|s| s.name.as_str())
    }
}
