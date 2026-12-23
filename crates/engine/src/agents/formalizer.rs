use sketch_domain::{DomainError, FormalSpec, TokenUsage};
use sketch_ports::{
    complete_structured_with_model, LlmClient, LlmImage, LlmMessage, LlmRequest, ModelKind,
};
use tokio_util::sync::CancellationToken;

const SYSTEM_PROMPT: &str = include_str!("../../../../prompts/formalizer.md");

/// Vision-Language agent converting a sketch image into a `FormalSpec`.
pub struct FormalizerAgent {
    max_schema_repairs: usize,
}

impl Default for FormalizerAgent {
    fn default() -> Self {
        Self::new(2)
    }
}

impl FormalizerAgent {
    #[must_use]
    pub const fn new(max_schema_repairs: usize) -> Self {
        Self { max_schema_repairs }
    }

    /// Analyzes the base64-encoded sketch image and returns a `FormalSpec` plus token usage.
    pub async fn run(
        &self,
        llm: &dyn LlmClient,
        media_type: &str,
        image_base64: &str,
        cancel: CancellationToken,
    ) -> Result<(FormalSpec, TokenUsage), DomainError> {
        let (spec, usage, _model) = self
            .run_with_model(llm, media_type, image_base64, cancel)
            .await?;
        Ok((spec, usage))
    }

    /// Same as `run`, also returning the model name reported by the LLM response.
    pub async fn run_with_model(
        &self,
        llm: &dyn LlmClient,
        media_type: &str,
        image_base64: &str,
        cancel: CancellationToken,
    ) -> Result<(FormalSpec, TokenUsage, String), DomainError> {
        let request = LlmRequest::new(
            ModelKind::Vision,
            vec![
                LlmMessage::system(SYSTEM_PROMPT),
                LlmMessage::user_with_image(
                    "Analyze this hand-drawn sketch and return a FormalSpec JSON object.",
                    LlmImage {
                        media_type: media_type.to_owned(),
                        base64_data: image_base64.to_owned(),
                    },
                ),
            ],
        );

        complete_structured_with_model::<FormalSpec>(
            llm,
            request,
            "FormalSpec",
            self.max_schema_repairs,
            cancel,
        )
        .await
    }
}
