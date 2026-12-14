//! The block registry: one entry per proven block, one entry per line
//! (append-hot, so parallel block branches merge without conflicts).

use crate::block::BlockDescriptor;
use crate::survivor::BLOCK as SURVIVOR_ACCESS_BLOCK;

/// Every registered studio block.
pub static BLOCKS: &[BlockDescriptor] = &[
    SURVIVOR_ACCESS_BLOCK,
];

/// Looks a block up by id.
pub fn block(id: &str) -> Option<&'static BlockDescriptor> {
    BLOCKS.iter().find(|b| b.id == id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn registry_has_survivor_access_with_unique_ids() {
        let b = block("survivor-access").expect("survivor-access registered");
        assert_eq!(b.id, SURVIVOR_ACCESS_BLOCK.id);
        for (i, a) in BLOCKS.iter().enumerate() {
            assert!(!a.id.is_empty());
            assert!(
                BLOCKS.iter().skip(i + 1).all(|c| c.id != a.id),
                "duplicate block id {}",
                a.id
            );
        }
        assert_eq!(block("no-such-block"), None);
    }

    #[test]
    fn every_block_declares_its_save_impact_and_cost() {
        for b in BLOCKS {
            // SaveImpact is a required enum field; the zero-impact cost card
            // is only believable with the structural facts recorded.
            let _ = b.save_impact.as_str();
            assert_eq!(b.cost.hooks as usize, b.hooks.len(), "{} cost/hooks disagree", b.id);
        }
    }
}
