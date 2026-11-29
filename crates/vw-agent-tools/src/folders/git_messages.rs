//! Ignore Git commit message operands when identifying shell paths.

// A Git commit message is data, even when its text happens to resemble a path. Stop treating
// `-m`/`--message` values as filesystem operands before the folder check sees them.
pub(super) fn git_commit_message_word(
    words: &[String],
    first_command: usize,
    index: usize,
) -> bool {
    if index <= first_command + 1
        || words.get(first_command).map(String::as_str) != Some("git")
        || words.get(first_command + 1).map(String::as_str) != Some("commit")
        || words[first_command + 2..index]
            .iter()
            .any(|word| word == "--")
    {
        return false;
    }
    let word = words[index].as_str();
    word.starts_with("--message=")
        || (word.starts_with("-m") && word.len() > 2)
        || matches!(words[index - 1].as_str(), "-m" | "--message")
}
