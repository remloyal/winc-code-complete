//! FIM prompt templates, adapted from Continue's `AutocompleteTemplate.ts`.
//! Used when a provider does not expose a native `prompt` + `suffix` FIM endpoint
//! (e.g. a generic OpenAI-compatible `/completions` server).

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TemplateId {
    Auto,
    QwenCoder,
    DeepSeek,
    Codestral,
    StarCoder,
    CodeLlama,
    CodeGemma,
    Granite4,
    SeedCoder,
    HoleFiller,
}

impl TemplateId {
    pub fn parse(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "qwen-coder" | "qwen_coder" | "qwen" => Self::QwenCoder,
            "deepseek" => Self::DeepSeek,
            "codestral" => Self::Codestral,
            "starcoder" | "stable-code" | "stablecode" => Self::StarCoder,
            "codellama" | "code-llama" => Self::CodeLlama,
            "codegemma" | "code-gemma" => Self::CodeGemma,
            "granite4" | "granite-4" => Self::Granite4,
            "seed-coder" | "seedcoder" => Self::SeedCoder,
            "hole-filler" | "holefiller" | "hole_filler" => Self::HoleFiller,
            _ => Self::Auto,
        }
    }

    /// Model-name matching, following Continue's `getTemplateForModel` order.
    pub fn for_model(model: &str) -> Self {
        let m = model.to_ascii_lowercase();
        if m.contains("qwen") && m.contains("coder") {
            Self::QwenCoder
        } else if m.contains("granite") && m.contains("4") {
            Self::Granite4
        } else if m.contains("seed") && m.contains("coder") {
            Self::SeedCoder
        } else if m.contains("starcoder")
            || m.contains("star-coder")
            || m.contains("starchat")
            || m.contains("octocoder")
            || m.contains("stable")
            || m.contains("codeqwen")
            || m.contains("qwen")
        {
            Self::StarCoder
        } else if m.contains("codestral") {
            Self::Codestral
        } else if m.contains("codegemma") {
            Self::CodeGemma
        } else if m.contains("codellama") {
            Self::CodeLlama
        } else if m.contains("deepseek") {
            Self::DeepSeek
        } else if m.contains("gpt")
            || m.contains("davinci")
            || m.contains("claude")
            || m.contains("granite3")
            || m.contains("granite-3")
        {
            Self::HoleFiller
        } else {
            Self::StarCoder
        }
    }

    pub fn resolve(setting: &str, model: &str) -> Self {
        let id = Self::parse(setting);
        if id == Self::Auto {
            Self::for_model(model)
        } else {
            id
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledPrompt {
    pub prompt: String,
    pub stop_tokens: Vec<String>,
}

fn strings(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

/// Compiles `prefix` / `suffix` into a single prompt for the given template.
pub fn compile(id: TemplateId, prefix: &str, suffix: &str) -> CompiledPrompt {
    let id = if id == TemplateId::Auto {
        TemplateId::StarCoder
    } else {
        id
    };
    match id {
        TemplateId::QwenCoder => CompiledPrompt {
            prompt: format!("<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>"),
            stop_tokens: strings(&[
                "<|endoftext|>",
                "<|fim_prefix|>",
                "<|fim_middle|>",
                "<|fim_suffix|>",
                "<|fim_pad|>",
                "<|repo_name|>",
                "<|file_sep|>",
                "<|im_start|>",
                "<|im_end|>",
            ]),
        },
        TemplateId::DeepSeek => CompiledPrompt {
            prompt: format!("<｜fim▁begin｜>{prefix}<｜fim▁hole｜>{suffix}<｜fim▁end｜>"),
            stop_tokens: strings(&[
                "<｜fim▁begin｜>",
                "<｜fim▁hole｜>",
                "<｜fim▁end｜>",
                "<｜end▁of▁sentence｜>",
            ]),
        },
        TemplateId::Codestral => CompiledPrompt {
            prompt: format!("[SUFFIX]{suffix}[PREFIX]{prefix}"),
            stop_tokens: strings(&["[PREFIX]", "[SUFFIX]"]),
        },
        TemplateId::StarCoder => CompiledPrompt {
            prompt: format!("<fim_prefix>{prefix}<fim_suffix>{suffix}<fim_middle>"),
            stop_tokens: strings(&[
                "<fim_prefix>",
                "<fim_suffix>",
                "<fim_middle>",
                "<file_sep>",
                "<|endoftext|>",
                "</fim_middle>",
                "</code>",
            ]),
        },
        TemplateId::CodeLlama => CompiledPrompt {
            prompt: format!("<PRE> {prefix} <SUF>{suffix} <MID>"),
            stop_tokens: strings(&["<PRE>", "<SUF>", "<MID>", "<EOT>"]),
        },
        TemplateId::CodeGemma => CompiledPrompt {
            prompt: format!("<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>"),
            stop_tokens: strings(&[
                "<|fim_prefix|>",
                "<|fim_suffix|>",
                "<|fim_middle|>",
                "<|file_separator|>",
                "<end_of_turn>",
                "<eos>",
            ]),
        },
        TemplateId::Granite4 => CompiledPrompt {
            prompt: format!("<|fim_prefix|>{prefix}<|fim_suffix|>{suffix}<|fim_middle|>"),
            stop_tokens: strings(&[
                "<|end_of_text|>",
                "<|fim_prefix|>",
                "<|fim_middle|>",
                "<|fim_suffix|>",
                "<|fim_pad|>",
            ]),
        },
        TemplateId::SeedCoder => CompiledPrompt {
            prompt: format!("<[fim-prefix]>{prefix}<[fim-suffix]>{suffix}<[fim-middle]>"),
            stop_tokens: strings(&[
                "<[end▁of▁sentence]>",
                "<[fim-prefix]>",
                "<[fim-middle]>",
                "<[fim-suffix]>",
                "<[PAD▁TOKEN]>",
                "<[SEP▁TOKEN]>",
                "<[begin▁of▁sentence]>",
            ]),
        },
        TemplateId::HoleFiller => CompiledPrompt {
            prompt: format!(
                "You are a HOLE FILLER. Complete the code at {{{{FILL_HERE}}}} inside the <QUERY> block.\n\
                 Answer ONLY with the completion wrapped in <COMPLETION>...</COMPLETION>, including \
                 context-aware indentation, with no explanation.\n\n\
                 <QUERY>\n{prefix}{{{{FILL_HERE}}}}{suffix}\n</QUERY>\n<COMPLETION>"
            ),
            stop_tokens: strings(&["</COMPLETION>"]),
        },
        TemplateId::Auto => unreachable!("Auto is resolved before compile"),
    }
}

/// Compiles with cross-file `context` injected using each model family's multi-file format
/// (Qwen `<|file_sep|>`, Codestral `+++++ path`, StarCoder `<file_sep>`), falling back to
/// prepending the context to the prefix for other templates.
pub fn compile_with_context(
    setting: &str,
    model: &str,
    prefix: &str,
    suffix: &str,
    context: &str,
    current_path: &str,
    repo_name: &str,
) -> (TemplateId, CompiledPrompt) {
    let id = TemplateId::resolve(setting, model);
    if context.trim().is_empty() {
        return (id, compile(id, prefix, suffix));
    }
    let context = context.trim_end();
    let compiled = match id {
        TemplateId::QwenCoder => {
            let mut prompt = String::new();
            if !repo_name.is_empty() {
                prompt.push_str("<|repo_name|>");
                prompt.push_str(repo_name);
                prompt.push('\n');
            }
            prompt.push_str("<|file_sep|>");
            prompt.push_str(current_path);
            prompt.push('\n');
            prompt.push_str(context);
            prompt.push_str("\n<|file_sep|>");
            prompt.push_str(current_path);
            prompt.push_str("\n<|fim_prefix|>");
            prompt.push_str(prefix);
            prompt.push_str("<|fim_suffix|>");
            prompt.push_str(suffix);
            prompt.push_str("<|fim_middle|>");
            CompiledPrompt {
                prompt,
                stop_tokens: compile(TemplateId::QwenCoder, "", "").stop_tokens,
            }
        }
        TemplateId::Codestral => CompiledPrompt {
            prompt: format!("[SUFFIX]{suffix}[PREFIX]{context}\n\n+++++ {current_path}\n{prefix}"),
            stop_tokens: strings(&["[PREFIX]", "[SUFFIX]", "\n+++++ "]),
        },
        TemplateId::StarCoder => CompiledPrompt {
            prompt: format!(
                "<file_sep>{context}<file_sep><fim_prefix>{prefix}<fim_suffix>{suffix}<fim_middle>"
            ),
            stop_tokens: compile(TemplateId::StarCoder, "", "").stop_tokens,
        },
        _ => compile(id, &format!("{context}\n{prefix}"), suffix),
    };
    (id, compiled)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_names_map_to_templates() {
        assert_eq!(
            TemplateId::for_model("qwen2.5-coder:7b"),
            TemplateId::QwenCoder
        );
        assert_eq!(
            TemplateId::for_model("deepseek-coder-1.3b"),
            TemplateId::DeepSeek
        );
        assert_eq!(
            TemplateId::for_model("codestral-latest"),
            TemplateId::Codestral
        );
        assert_eq!(
            TemplateId::for_model("starcoder2-3b"),
            TemplateId::StarCoder
        );
        assert_eq!(TemplateId::for_model("codellama-7b"), TemplateId::CodeLlama);
        assert_eq!(TemplateId::for_model("codegemma-2b"), TemplateId::CodeGemma);
        assert_eq!(TemplateId::for_model("granite-4-8b"), TemplateId::Granite4);
        assert_eq!(
            TemplateId::for_model("seed-coder-8b"),
            TemplateId::SeedCoder
        );
        assert_eq!(TemplateId::for_model("gpt-4o"), TemplateId::HoleFiller);
        assert_eq!(
            TemplateId::for_model("claude-sonnet"),
            TemplateId::HoleFiller
        );
        assert_eq!(
            TemplateId::for_model("unknown-model"),
            TemplateId::StarCoder
        );
        assert_eq!(
            TemplateId::resolve("qwen-coder", "gpt-4o"),
            TemplateId::QwenCoder
        );
        assert_eq!(
            TemplateId::resolve("auto", "deepseek-v3"),
            TemplateId::DeepSeek
        );
    }

    #[test]
    fn injects_cross_file_context_per_template() {
        let (_, qwen) = compile_with_context(
            "qwen-coder",
            "qwen2.5-coder:7b",
            "PRE",
            "SUF",
            "// helpers.py\ndef helper():\n    pass",
            "main.py",
            "repo",
        );
        assert!(qwen
            .prompt
            .starts_with("<|repo_name|>repo\n<|file_sep|>main.py\n"));
        assert!(qwen.prompt.contains("helper()"));
        assert!(qwen
            .prompt
            .contains("<|fim_prefix|>PRE<|fim_suffix|>SUF<|fim_middle|>"));

        let (_, codestral) = compile_with_context(
            "codestral",
            "codestral",
            "PRE",
            "SUF",
            "// ctx",
            "main.py",
            "repo",
        );
        assert!(codestral
            .prompt
            .starts_with("[SUFFIX]SUF[PREFIX]// ctx\n\n+++++ main.py\nPRE"));

        let (_, starcoder) = compile_with_context(
            "starcoder",
            "starcoder2",
            "PRE",
            "SUF",
            "// ctx",
            "main.py",
            "repo",
        );
        assert!(starcoder
            .prompt
            .starts_with("<file_sep>// ctx<file_sep><fim_prefix>PRE"));

        let (_, deepseek) = compile_with_context(
            "deepseek",
            "deepseek-coder",
            "PRE",
            "SUF",
            "// ctx",
            "main.py",
            "repo",
        );
        assert!(deepseek
            .prompt
            .starts_with("<｜fim▁begin｜>// ctx\nPRE<｜fim▁hole｜>SUF"));

        // No context -> identical to plain compile.
        let (_, plain) = compile_with_context("qwen-coder", "qwen", "PRE", "SUF", "  ", "m", "r");
        assert_eq!(
            plain.prompt,
            "<|fim_prefix|>PRE<|fim_suffix|>SUF<|fim_middle|>"
        );
    }

    #[test]
    fn compiles_expected_prompts() {
        let id = TemplateId::resolve("auto", "qwen2.5-coder:7b");
        assert_eq!(id, TemplateId::QwenCoder);
        let out = compile(id, "def f():\n", "\n");
        assert!(out.prompt.starts_with("<|fim_prefix|>def f():\n"));
        assert!(out.prompt.contains("<|fim_suffix|>"));
        assert!(out.prompt.ends_with("<|fim_middle|>"));
        assert!(out.stop_tokens.iter().any(|s| s == "<|fim_middle|>"));

        let c = compile(
            TemplateId::resolve("codestral", "codestral"),
            "PRE ",
            " SUF",
        );
        assert_eq!(c.prompt, "[SUFFIX] SUF[PREFIX]PRE ");
        assert_eq!(
            c.stop_tokens,
            vec!["[PREFIX]".to_string(), "[SUFFIX]".to_string()]
        );

        let h = compile(
            TemplateId::resolve("hole-filler", "gpt-4o"),
            "let x = ",
            ";",
        );
        assert!(h.prompt.contains("{{FILL_HERE}}"));
        assert!(h.stop_tokens.iter().any(|s| s == "</COMPLETION>"));
    }
}
