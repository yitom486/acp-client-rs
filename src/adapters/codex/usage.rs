use serde::Deserialize;

/// Counts for one model invocation or the server's cumulative snapshot.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub struct Tokens {
    /// Server-reported total.
    pub total_tokens: u64,
    /// Input including cache hits.
    pub input_tokens: u64,
    /// Cached portion of the input.
    pub cached_input_tokens: u64,
    /// Tokens written to the input cache.
    #[serde(default)]
    pub cache_write_input_tokens: u64,
    /// Output including reasoning.
    pub output_tokens: u64,
    /// Reasoning portion of output.
    pub reasoning_output_tokens: u64,
}
/// Server snapshots, not additive deltas or account balances.
#[derive(Deserialize, Clone, Debug, PartialEq, Eq)]
#[serde(rename_all = "camelCase")]
pub struct TokenUsage {
    /// Latest model invocation, potentially one of several in the turn.
    pub last: Tokens,
    /// Cumulative count provided by this thread.
    pub total: Tokens,
    /// Model capacity where available.
    pub model_context_window: Option<u64>,
}

impl Tokens {
    fn delta(&self, base: &Tokens) -> Option<Self> {
        Some(Self {
            total_tokens: self.total_tokens.checked_sub(base.total_tokens)?,
            input_tokens: self.input_tokens.checked_sub(base.input_tokens)?,
            output_tokens: self.output_tokens.checked_sub(base.output_tokens)?,
            cached_input_tokens: self
                .cached_input_tokens
                .checked_sub(base.cached_input_tokens)?,
            cache_write_input_tokens: self
                .cache_write_input_tokens
                .checked_sub(base.cache_write_input_tokens)?,
            reasoning_output_tokens: self
                .reasoning_output_tokens
                .checked_sub(base.reasoning_output_tokens)?,
        })
    }
}

#[derive(Default)]
pub(super) struct Meter {
    snapshot: Option<TokenUsage>,
    baseline: Option<Tokens>,
    fresh: bool,
    reported_write: bool,
    baseline_write: bool,
}
impl Meter {
    pub fn new(fresh: bool) -> Self {
        Self {
            fresh,
            ..Self::default()
        }
    }
    pub fn begin(&mut self) {
        self.baseline_write = self.fresh || self.reported_write;
        self.reported_write = false;
        self.baseline = if self.fresh {
            Some(Tokens::default())
        } else {
            self.snapshot.take().map(|s| s.total)
        };
        self.fresh = false;
    }
    pub fn update(&mut self, value: &serde_json::Value) {
        self.reported_write = value["total"]["cacheWriteInputTokens"].is_u64();
        self.snapshot = serde_json::from_value(value.clone()).ok();
    }
}

impl super::Conversation {
    #[cfg(feature = "runtimes")]
    pub(crate) fn reported_cache_write(&self, delta: bool) -> bool {
        self.usage.reported_write && (!delta || self.usage.baseline_write)
    }
    /// Latest server-reported snapshot in the active or most recent turn.
    pub fn token_usage(&self) -> Option<&TokenUsage> {
        self.usage.snapshot.as_ref()
    }
    /// Estimate context occupancy using the last invocation, never cumulative spending.
    pub fn context_usage(&self) -> Option<(u64, u64)> {
        let u = self.token_usage()?;
        Some((u.last.total_tokens, u.model_context_window?))
    }
    /// Difference of cumulative snapshots across a known boundary.
    /// Unknown after restoration or rollback, or when the counters reset.
    pub fn turn_usage(&self) -> Option<Tokens> {
        self.token_usage()?
            .total
            .delta(self.usage.baseline.as_ref()?)
    }
}
