use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationV1 {
    pub schema: String,
    pub title: String,
    pub surfaces: Vec<ApplicationSurfaceV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationSurfaceV1 {
    pub id: String,
    pub port: String,
    pub artifact_ref: String,
    pub entry: String,
    pub spa_fallback: bool,
}

/// A logical application surface. Unlike v1 it does not claim that an HTTP
/// endpoint is a file in a static artifact: a process or container publishes
/// this Port only after the Runner has established it.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationV2 {
    pub schema: String,
    pub title: String,
    pub surfaces: Vec<ApplicationSurfaceV2>,
    /// Logical connections the recipient must rebind for this Application.
    /// Values are runtime inputs and are never part of this object.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub bindings: Vec<ApplicationBindingV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationBindingV1 {
    pub id: String,
    pub protocol: String,
    pub required: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ApplicationSurfaceV2 {
    pub id: String,
    pub port: String,
    #[serde(default = "default_surface_path")]
    pub path: String,
}

fn default_surface_path() -> String {
    "/".to_owned()
}
