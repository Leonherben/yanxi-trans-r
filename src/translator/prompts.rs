use crate::models::{PromptPreset, TranslationRequest};

/// Build `(system_prompt, user_prompt)` for any LLM-backed engine according to the active scene preset.
pub fn build_llm_prompts(default_system_prompt: &str, req: &TranslationRequest) -> (String, String) {
    let clean = req.clean_text();
    let (system_prompt, mut user_prompt) = match req.preset {
        PromptPreset::Translate => (
            default_system_prompt.to_string(),
            format!(
                "Please translate the following text from {} into {}.\nOriginal text:\n{}",
                req.source_lang, req.target_lang, clean
            ),
        ),
        PromptPreset::Development => (
            "You are a senior software engineer and technical documentation translator. Translate software development text (API docs, code comments, error messages, CLI output, system architecture) accurately into the requested target language. Preserve code identifiers, inline code, CLI flags, paths, and standard engineering terminology naturally without awkward literal translation. Output ONLY the translated result without conversational filler.".to_string(),
            format!(
                "Translate the following software development / technical text from {} into {}, keeping code symbols and engineering terms accurate:\n\n{}",
                req.source_lang, req.target_lang, clean
            ),
        ),
        PromptPreset::Academic => (
            "You are an academic translator and technical editor. Produce accurate, formal, concise scholarly prose in the requested target language while preserving domain terminology. Output ONLY the translated text without greetings or conversational filler.".to_string(),
            format!(
                "Translate the following academic/technical text from {} into {} with precise terminology and formal scholarly register:\n\n{}",
                req.source_lang, req.target_lang, clean
            ),
        ),
        PromptPreset::Polish => {
            let target_desc = if req.target_lang == "auto" {
                "its original language".to_string()
            } else {
                req.target_lang.clone()
            };
            (
                "You are a native-level writing editor. Improve clarity, natural phrasing, and flow while preserving the exact original meaning. Output ONLY the polished text without explanations or quotes.".to_string(),
                format!(
                    "Polish and refine the following text into natural, idiomatic {target_desc} (translate first if needed while preserving meaning):\n\n{clean}"
                ),
            )
        }
        PromptPreset::Explain => (
            "You are a bilingual terminology and language tutor. Reply in the requested target language using concise Markdown (core meaning, brief etymology/domain context if helpful, and 1-2 short example sentences). Be concise and structured.".to_string(),
            format!(
                "Explain the meaning, domain usage, and nuance of the following text in {}:\n\n{}",
                req.target_lang, clean
            ),
        ),
    };

    if let Some(ref ctx) = req.context {
        user_prompt.push_str(&format!("\n\nContext information for reference:\n{ctx}"));
    }

    (system_prompt, user_prompt)
}
