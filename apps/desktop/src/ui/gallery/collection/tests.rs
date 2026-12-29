use super::*;

#[test]
fn favorite_and_offline_are_independent_and_old_activations_are_not_reused() {
    let all = Scope::All;
    let favorites = all.next();
    let missing = favorites.next();
    assert!(all.includes(true, false));
    assert!(favorites.includes(false, true));
    assert!(missing.includes(false, true));
    assert!(!favorites.includes(true, false));
    assert!(!missing.includes(true, true));
    assert!(missing.next() == Scope::All);
    let previous = Mount::default();
    previous.stage(0..1);
    let stale = previous.option_node(0);
    let refreshed = Mount::default();
    refreshed.stage(0..1);
    assert!(!previous.same(&refreshed));
    assert_ne!(stale, refreshed.option_node(0));
    previous.stage(2..3);
    previous.stage(0..1);
    assert_ne!(stale, previous.option_node(0));
}
