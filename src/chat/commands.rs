//! Slash command expansion: built-in commands plus workspace custom commands loaded from
//! `.winc-complete/commands/*.md` (and subdirectories mapping to `:` namespaces such as
//! `git/commit.md` → `git:commit`). A custom command file's name is the command name; optional
//! frontmatter provides `description` and `argument-hint` (or `argumentHint`), and the body may
//! contain `$ARGUMENTS` which is replaced with the text after the command (or arguments appended).
//!
//! Argument schema/candidate/workspace scanning lives in `args.rs`; custom command loading and
//! frontmatter parsing lives in `load.rs`.

mod args;
mod load;

#[cfg(test)]
mod tests;

#[allow(unused_imports)]
pub use args::{
    argument_hint_choices, arguments_hint_text, cached_workspace_root,
    clamped_local_argument_state, command_arguments_from_hint, current_local_argument_state,
    custom_command_argument_hint, local_argument_candidates, local_builtin_argument_hint,
    local_command_arguments, replace_local_argument_choice, workspace_argument_candidates,
    ArgumentKind, CommandArgument, LocalArgumentState, LocalArgumentToken,
    LOCAL_BUILTIN_COMMAND_NAMES,
};
#[allow(unused_imports)]
pub use load::{
    expand_slash_command, load_commands, load_prompt_file, CustomCommand, MAX_COMMANDS,
};
