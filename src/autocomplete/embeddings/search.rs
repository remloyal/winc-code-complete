use super::{EmbeddingIndex, IndexedChunk};

/// Cosine-similarity search over indexed chunks, ordered by descending score.
pub fn search<'a>(
    index: &'a EmbeddingIndex,
    query_vec: &[f32],
    top_k: usize,
) -> Vec<(f32, &'a IndexedChunk)> {
    if query_vec.is_empty() || top_k == 0 {
        return Vec::new();
    }
    let query_norm = vector_norm(query_vec);
    if query_norm == 0.0 || !query_norm.is_finite() {
        return Vec::new();
    }
    let mut scored: Vec<(f32, &IndexedChunk)> = Vec::new();
    for chunk in &index.chunks {
        if chunk.vector.len() != query_vec.len() {
            continue;
        }
        let chunk_norm = vector_norm(&chunk.vector);
        if chunk_norm == 0.0 || !chunk_norm.is_finite() {
            continue;
        }
        let dot: f64 = query_vec
            .iter()
            .zip(&chunk.vector)
            .map(|(a, b)| (*a as f64) * (*b as f64))
            .sum();
        let score = (dot / (query_norm * chunk_norm)) as f32;
        if score.is_finite() {
            scored.push((score, chunk));
        }
    }
    scored.sort_by(|a, b| {
        b.0.partial_cmp(&a.0)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.1.path.cmp(&b.1.path))
            .then_with(|| a.1.start_line.cmp(&b.1.start_line))
            .then_with(|| a.1.end_line.cmp(&b.1.end_line))
    });
    scored.truncate(top_k);
    scored
}

/// Formats search results as `// path:start-end (score 0.87)` blocks.
pub fn format_results(results: &[(f32, &IndexedChunk)], max_chars: usize) -> String {
    if max_chars == 0 {
        return String::new();
    }
    let mut out = String::new();
    let mut used = 0usize;
    for (score, chunk) in results {
        if used >= max_chars {
            break;
        }
        let score = if *score == 0.0 { 0.0f32 } else { *score };
        let block = format!(
            "// {}:{}-{} (score {:.2})\n{}\n\n",
            chunk.path,
            chunk.start_line,
            chunk.end_line,
            score,
            chunk.text.trim_end()
        );
        let block_chars = block.chars().count();
        let remaining = max_chars - used;
        if block_chars <= remaining {
            out.push_str(&block);
            used += block_chars;
        } else {
            if used == 0 {
                out.extend(block.chars().take(remaining));
            }
            break;
        }
    }
    out
}

fn vector_norm(vector: &[f32]) -> f64 {
    vector
        .iter()
        .map(|value| (*value as f64) * (*value as f64))
        .sum::<f64>()
        .sqrt()
}
