use serde::{Deserialize, Serialize};

#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum OptionMapError {
    #[error("option map needs 1..=255 action ids")]
    Size,
    #[error("duplicate or empty action id in option map")]
    DuplicateOrEmpty,
}

/// Maps neutral option keys (`o0`, `o1`, ...) to action ids.
///
/// `option_ids` is stored in CANONICAL (sorted) order, and a key is the index
/// into that list, so the key of an action never depends on the order the
/// caller listed the actions or on the order they are presented to the model.
/// `order_seed` only drives the presentation permutation, which lets us measure
/// option-order sensitivity without changing the mapping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct OptionMap {
    pub option_ids: Vec<String>,
    pub order_seed: u64,
}

impl OptionMap {
    pub fn new(
        action_ids: impl IntoIterator<Item = String>,
        order_seed: u64,
    ) -> Result<Self, OptionMapError> {
        let mut option_ids: Vec<String> = action_ids.into_iter().collect();
        if option_ids.is_empty() || option_ids.len() > 255 {
            return Err(OptionMapError::Size);
        }
        option_ids.sort();
        if option_ids.iter().any(|id| id.is_empty()) || option_ids.windows(2).any(|w| w[0] == w[1])
        {
            return Err(OptionMapError::DuplicateOrEmpty);
        }
        Ok(Self {
            option_ids,
            order_seed,
        })
    }

    pub fn key_at(index: usize) -> String {
        format!("o{index}")
    }

    pub fn key_for_action(&self, action_id: &str) -> Option<String> {
        self.option_ids
            .iter()
            .position(|id| id == action_id)
            .map(Self::key_at)
    }

    pub fn action_for_key(&self, key: &str) -> Option<&str> {
        let index: usize = key.strip_prefix('o')?.parse().ok()?;
        // Reject non-canonical spellings such as "o01" or "o+1".
        if Self::key_at(index) != key {
            return None;
        }
        self.option_ids.get(index).map(String::as_str)
    }

    /// Indices into `option_ids` in the order options are shown to the model.
    /// Seed 0 is the canonical order; other seeds give a deterministic
    /// Fisher-Yates permutation (splitmix64).
    pub fn presentation_order(&self) -> Vec<usize> {
        let mut order: Vec<usize> = (0..self.option_ids.len()).collect();
        if self.order_seed == 0 {
            return order;
        }
        let mut state = self.order_seed;
        for i in (1..order.len()).rev() {
            let j = (splitmix64(&mut state) % (i as u64 + 1)) as usize;
            order.swap(i, j);
        }
        order
    }
}

fn splitmix64(state: &mut u64) -> u64 {
    *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
    let mut z = *state;
    z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
    z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
    z ^ (z >> 31)
}
