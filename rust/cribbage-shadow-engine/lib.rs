pub mod artifacts;
pub mod board;
#[path = "board_matrix_ace.rs"]
pub mod board_matrix;
pub mod cards;
pub mod decision;
pub mod dynamic;
pub mod game;
pub mod information_set;
pub mod joint_scores;
pub mod model;
pub mod model132;
pub mod model1323;
pub mod model284_crib_ranks;
mod model284_corrections;
mod model284_beliefs;
#[cfg(test)]
mod model284_late_tests;
mod model20_discards;
mod model203_discards;
mod model203_crib;
pub mod model162;
pub mod model90;
pub mod model91;
pub mod model91_discard;
pub mod model_id;
pub mod myrmidon;
pub mod playout;
pub mod policy;
pub mod policy_transition;
pub mod progress;
pub mod sidecar;

#[cfg(test)]
mod tests {
    #[test]
    fn card_self_test_passes() {
        crate::cards::self_test().expect("card self-test should pass");
    }
}
