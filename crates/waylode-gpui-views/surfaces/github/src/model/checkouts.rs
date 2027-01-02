// SPDX-FileCopyrightText: 2026 Bharath Chandra Vaddaram
// SPDX-License-Identifier: MIT OR Apache-2.0

//! Which open checkout holds a repository of a cross-repository list.

use std::collections::HashMap;

/// The first open checkout of each repository, by its lower-case reference.
/// One whose repository could not be read is left out.
pub fn by_repository(read: &[(String, Option<String>)]) -> HashMap<String, String> {
    let mut found = HashMap::new();
    for (path, repository) in read {
        if let Some(name) = repository.as_ref().filter(|name| !name.is_empty()) {
            found
                .entry(name.to_lowercase())
                .or_insert_with(|| path.clone());
        }
    }
    found
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_first_checkout_of_a_repository_wins_and_unread_ones_are_left_out() {
        let read = |path: &str, name: Option<&str>| (path.to_string(), name.map(str::to_string));
        let found = by_repository(&[
            read("/a", Some("Acme/App")),
            read("/b", Some("acme/app")),
            read("/c", None),
            read("/d", Some("")),
        ]);
        assert_eq!(found.len(), 1);
        assert_eq!(found["acme/app"], "/a");
    }
}
