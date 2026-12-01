//! Bounded resynchronization skips unchanged ink between independent edits.
//! A plain prefix/suffix diff treats everything between two inserted decorations
//! as changed. This remains linear with a small fixed lookahead; missed matches
//! only enlarge damage, never omit changed pixels.
pub(super) fn changed<'a, T: PartialEq>(old: &'a [T], new: &'a [T]) -> Vec<&'a T> {
    const LOOKAHEAD: usize = 16;
    let prefix = old.iter().zip(new).take_while(|(a, b)| a == b).count();
    let (old, new) = (&old[prefix..], &new[prefix..]);
    let suffix = old
        .iter()
        .rev()
        .zip(new.iter().rev())
        .take_while(|(a, b)| a == b)
        .count();
    let (mut old, mut new) = (&old[..old.len() - suffix], &new[..new.len() - suffix]);
    let mut changed = vec![];
    while !old.is_empty() && !new.is_empty() {
        if old[0] == new[0] {
            old = &old[1..];
            new = &new[1..];
            continue;
        }
        let removed = old.iter().take(LOOKAHEAD + 1).position(|c| c == &new[0]);
        let added = new.iter().take(LOOKAHEAD + 1).position(|c| c == &old[0]);
        match (removed, added) {
            (Some(n), None) => {
                changed.extend(&old[..n]);
                old = &old[n..];
            }
            (Some(n), Some(m)) if n <= m => {
                changed.extend(&old[..n]);
                old = &old[n..];
            }
            (_, Some(n)) => {
                changed.extend(&new[..n]);
                new = &new[n..];
            }
            _ => {
                changed.extend([&old[0], &new[0]]);
                old = &old[1..];
                new = &new[1..];
            }
        }
    }
    changed.extend(old);
    changed.extend(new);
    changed
}
