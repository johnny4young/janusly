use serde_json::{json, Value};

use crate::orgconfig::json_number;

#[derive(Debug, Clone)]
pub struct DecisionCandidate {
    pub node_id: String,
    pub avg_cost: f64,
    pub avg_latency_ms: f64,
    pub success_rate: f64,
}

#[derive(Debug, Clone)]
pub struct RankedDecisionCandidate {
    pub node_id: String,
    pub score: f64,
    pub cost: f64,
    pub latency: f64,
    pub quality: f64,
    pub penalty: f64,
}

impl RankedDecisionCandidate {
    fn to_json(&self) -> Value {
        json!({
            "breakdown": {
                "cost": json_number(self.cost),
                "latency": json_number(self.latency),
                "penalty": json_number(self.penalty),
                "quality": json_number(self.quality),
            },
            "nodeId": self.node_id,
            "score": json_number(self.score),
        })
    }
}

pub fn score_candidate_default(candidate: &DecisionCandidate) -> RankedDecisionCandidate {
    let penalty = 1.0 - candidate.success_rate;
    let score = 0.4 * candidate.avg_cost + 0.4 * candidate.avg_latency_ms + 0.2 * penalty;
    RankedDecisionCandidate {
        node_id: candidate.node_id.clone(),
        score,
        cost: candidate.avg_cost,
        latency: candidate.avg_latency_ms,
        quality: candidate.success_rate,
        penalty,
    }
}

/// Formats a float identically to Go's `fmt.Sprintf("%v", v)` for finite values.
fn format_causal_float(v: f64) -> String {
    if v == 0.0 {
        return "0".to_owned();
    }
    // Use ryu / serde_json formatting for compact round-trip representation, trimming ".0".
    let s = serde_json::Number::from_f64(v)
        .map(|n| n.to_string())
        .unwrap_or_else(|| format!("{v}"));
    s.strip_suffix(".0").unwrap_or(&s).to_owned()
}

pub fn replay_decision(
    chosen_node_id: &str,
    candidates: &[DecisionCandidate],
    strategy: &str,
) -> Value {
    let mut ranking: Vec<RankedDecisionCandidate> =
        candidates.iter().map(score_candidate_default).collect();

    match strategy {
        "cheapest" => ranking.sort_by(|a, b| a.cost.total_cmp(&b.cost)),
        "fastest" => ranking.sort_by(|a, b| a.latency.total_cmp(&b.latency)),
        _ => ranking.sort_by(|a, b| a.score.total_cmp(&b.score)),
    }

    let best = ranking.first();
    let chosen = best.map(|first| {
        ranking
            .iter()
            .find(|c| c.node_id == chosen_node_id)
            .unwrap_or(first)
    });

    let mut alternatives: Vec<Value> = Vec::new();
    if let Some(ch) = chosen {
        for item in &ranking {
            if item.node_id == ch.node_id {
                continue;
            }
            alternatives.push(json!({
                "breakdown": {
                    "cost": json_number(item.cost),
                    "latency": json_number(item.latency),
                    "penalty": json_number(item.penalty),
                    "quality": json_number(item.quality),
                },
                "costDelta": json_number(item.cost - ch.cost),
                "latencyDelta": json_number(item.latency - ch.latency),
                "nodeId": item.node_id,
                "qualityDelta": json_number(item.quality - ch.quality),
                "scoreDelta": json_number(item.score - ch.score),
            }));
        }
    }

    let explanation = match (chosen, best) {
        (Some(ch), Some(b)) => format!(
            "Chosen {} because it ranked with score={}. Best replay candidate is {}.",
            ch.node_id,
            format_causal_float(ch.score),
            b.node_id
        ),
        _ => "No candidate could be replayed.".to_owned(),
    };

    json!({
        "alternatives": alternatives,
        "best": best.map(RankedDecisionCandidate::to_json),
        "chosen": chosen.map(RankedDecisionCandidate::to_json),
        "explanation": explanation,
        "ranking": ranking.iter().map(RankedDecisionCandidate::to_json).collect::<Vec<_>>(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replays_decision_ranking_and_deltas() {
        let out = replay_decision(
            "n2",
            &[
                DecisionCandidate {
                    node_id: "n1".into(),
                    avg_cost: 0.1,
                    avg_latency_ms: 10.0,
                    success_rate: 1.0,
                },
                DecisionCandidate {
                    node_id: "n2".into(),
                    avg_cost: 0.2,
                    avg_latency_ms: 20.0,
                    success_rate: 1.0,
                },
            ],
            "auto",
        );
        assert_eq!(out["best"]["nodeId"], "n1");
        assert_eq!(out["chosen"]["nodeId"], "n2");
        assert_eq!(out["alternatives"].as_array().unwrap().len(), 1);
    }
}
