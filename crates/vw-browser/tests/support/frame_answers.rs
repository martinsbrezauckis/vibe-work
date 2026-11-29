//! Evaluates real-page fixture frames through `DevTools` or the page transport.
//! Depends on the shared fixture engine and frame answer type.
use super::*;

impl PageEngine {
    /// Evaluates through the chosen host transport before applying the test's fault switches.
    pub(super) async fn frame_answers(
        &self,
        frame: Option<String>,
        script: &str,
        input: bool,
    ) -> Result<Vec<vw_preview::FrameAnswer>, EngineError> {
        let isolated = self.isolate_scripts.load(Ordering::Relaxed);
        // The DevTools registry is isolated by construction; page-world fixtures keep their own path.
        let answers = if cdp_frames() && !self.page_world.load(Ordering::Relaxed) {
            self.cdp_frames(frame, script.to_owned(), input).await?
        } else {
            let value = self
                .rpc(json!({"op":"frames", "frame":frame, "script":script, "isolated":isolated}))
                .await?;
            value
                .as_array()
                .unwrap()
                .iter()
                .map(|v| vw_preview::FrameAnswer {
                    id: v["id"].as_str().unwrap().into(),
                    generation: v["generation"].as_u64(),
                    main: v["main"] == true,
                    url: v["url"].as_str().unwrap().into(),
                    origin: v["origin"].as_str().map(str::to_owned),
                    value: v["value"].as_str().unwrap().into(),
                })
                .collect::<Vec<_>>()
        };
        Ok(answers)
    }
}
