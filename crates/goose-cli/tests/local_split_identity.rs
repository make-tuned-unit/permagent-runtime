use permagent::cost_router::reviewer_pick::{
    known_physical_family_of, select_reviewer_for_contributors, ContributorFamilies,
};
use permagent::cost_router::role_map::RoleModel;
use std::collections::BTreeSet;

#[test]
fn local_split_can_receive_independent_review() {
    let family = known_physical_family_of("local_code_split", "local-code-split")
        .expect("the deployed MiniCPM worker must have a physical family");
    assert_eq!(family, "openbmb");
    let contributors = BTreeSet::from([family]);
    let reviewer = RoleModel {
        provider: "minimax".into(),
        model: "MiniMax-M4".into(),
    };
    assert!(select_reviewer_for_contributors(
        ContributorFamilies::Known(&contributors),
        Some(&reviewer),
        None,
        &[],
        10,
    )
    .pick()
    .is_some());
}

#[test]
fn arbitrary_proxy_aliases_still_fail_closed() {
    assert_eq!(
        known_physical_family_of("local_code_split", "unknown"),
        None
    );
    assert_eq!(
        known_physical_family_of("unknown_proxy", "local-code-split"),
        None
    );
    assert!(
        select_reviewer_for_contributors(ContributorFamilies::Unknown, None, None, &[], 10,)
            .pick()
            .is_none()
    );
}
