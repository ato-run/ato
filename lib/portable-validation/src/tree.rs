use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableTreeV1 {
    pub schema: String,
    pub entries: Vec<PortableTreeEntryV1>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct PortableTreeEntryV1 {
    pub path: String,
    pub content_ref: String,
    pub size: u64,
    pub media_type: String,
}
