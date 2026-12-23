use schemars::JsonSchema;
use serde::{Deserialize, Serialize};

use crate::error::DomainError;

const PNG_MAGIC: &[u8; 8] = b"\x89PNG\r\n\x1a\n";
const JPEG_MAGIC: &[u8; 3] = b"\xFF\xD8\xFF";

/// Supported input sketch image formats.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImageFormat {
    Png,
    Jpeg,
}

impl ImageFormat {
    /// Returns the MIME type for the image format.
    #[must_use]
    pub const fn mime_type(self) -> &'static str {
        match self {
            Self::Png => "image/png",
            Self::Jpeg => "image/jpeg",
        }
    }
}

/// Validates image size and magic bytes without performing any IO.
pub fn validate_image_bytes(bytes: &[u8], max_bytes: usize) -> Result<ImageFormat, DomainError> {
    if bytes.is_empty() {
        return Err(DomainError::InvalidImage {
            reason: "image file is empty".to_owned(),
        });
    }

    if bytes.len() > max_bytes {
        return Err(DomainError::ImageTooLarge {
            size_bytes: bytes.len(),
            max_bytes,
        });
    }

    if bytes.starts_with(PNG_MAGIC) {
        return Ok(ImageFormat::Png);
    }

    if bytes.starts_with(JPEG_MAGIC) {
        return Ok(ImageFormat::Jpeg);
    }

    Err(DomainError::InvalidImage {
        reason: "unsupported image format; expected PNG or JPEG magic bytes".to_owned(),
    })
}

/// A component extracted from the hand-drawn sketch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct ComponentSpec {
    pub name: String,
    pub component_type: String,
    pub description: String,
    #[serde(default)]
    pub responsibilities: Vec<String>,
}

/// A directional relationship between two sketch components.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct RelationshipSpec {
    pub from: String,
    pub to: String,
    pub kind: String,
    pub description: String,
}

/// Formal specification produced by `FormalizerAgent` from the input sketch.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FormalSpec {
    pub summary: String,
    #[serde(default)]
    pub components: Vec<ComponentSpec>,
    #[serde(default)]
    pub relationships: Vec<RelationshipSpec>,
    #[serde(default)]
    pub constraints: Vec<String>,
}

/// A single functional requirement derived from a `FormalSpec`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct FunctionalRequirement {
    pub id: String,
    pub title: String,
    pub description: String,
    pub priority: String,
}

/// An objective acceptance criterion checked during verification.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct AcceptanceCriterion {
    pub id: String,
    pub description: String,
    pub verification_method: String,
}

/// Target runtime environment and infrastructure derived by the Business Analyst Agent.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct EnvironmentSpec {
    #[serde(default)]
    pub languages: Vec<String>,
    #[serde(default)]
    pub frameworks: Vec<String>,
    #[serde(default)]
    pub services: Vec<String>,
    #[serde(default)]
    pub system_requirements: Vec<String>,
    #[serde(default)]
    pub environment_variables: Vec<String>,
}

/// Structured requirements produced by `RequirementsAgent`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize, JsonSchema)]
pub struct JobRequirements {
    #[serde(default)]
    pub functional_requirements: Vec<FunctionalRequirement>,
    #[serde(default)]
    pub non_functional_requirements: Vec<String>,
    #[serde(default)]
    pub acceptance_criteria: Vec<AcceptanceCriterion>,
    #[serde(default)]
    pub verification_commands: Vec<String>,
    #[serde(default)]
    pub environment: EnvironmentSpec,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn validates_png_and_jpeg_magic_bytes() {
        let png = b"\x89PNG\r\n\x1a\nrest";
        assert_eq!(validate_image_bytes(png, 1024), Ok(ImageFormat::Png));

        let jpeg = b"\xFF\xD8\xFF\xE0rest";
        assert_eq!(validate_image_bytes(jpeg, 1024), Ok(ImageFormat::Jpeg));
    }

    #[test]
    fn rejects_empty_oversized_and_unknown_images() {
        assert!(matches!(
            validate_image_bytes(b"", 1024),
            Err(DomainError::InvalidImage { .. })
        ));
        assert!(matches!(
            validate_image_bytes(b"\x89PNG\r\n\x1a\n12345", 8),
            Err(DomainError::ImageTooLarge {
                size_bytes: 13,
                max_bytes: 8
            })
        ));
        assert!(matches!(
            validate_image_bytes(b"GIF89a...", 1024),
            Err(DomainError::InvalidImage { .. })
        ));
    }
}
