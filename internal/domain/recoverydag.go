// Contract-vs-DAG semantic rules, implements the contract's
// workflow-validation.ts: fail-closed SAVE constraints, not best-effort
// runtime warnings. A quarantine detector must DOMINATE every declared or
// actual write-side effect (no root path may reach the effect without
// passing the source), deferred-completion sources are rejected because
// their completion persists outside the inline interception point, and
// router sources are rejected for quarantine because branch skips may
// already be persisted before replacement.
package domain

import "slices"

// deferredCompletionNodeTypes complete outside the inline semantic
// interception point (reference set, verbatim).
var deferredCompletionNodeTypes = map[string]bool{
	"approval": true, "human_form": true, "subworkflow": true,
	"wait_until": true, "webhook": true,
}

// SemanticFixtureOutcome is the neutral fixture-replay result the caller
// injects (the runtime evaluator lives outside domain to keep this
// package grammar-free — same seam pattern as ExpressionValidator).
type SemanticFixtureOutcome struct {
	ID                   string
	SourceNodeID         string
	Expected             string
	Actual               string
	Passed               bool
	ViolationDetectorIDs []string
}

// SemanticFixtureEvaluator replays a contract's bounded fixtures with the
// exact runtime evaluator. Nil skips the replay rules (pure-domain
// callers); every product surface injects the real one.
type SemanticFixtureEvaluator func(contract *RecoveryContract) []SemanticFixtureOutcome

// semanticDagIndex is what the semantic contract rules look up about the
// DAG: nodes by id, which nodes carry a detector, and every effect node a
// quarantine detector must dominate (declared or actually write-side).
type semanticDagIndex struct {
	nodeByID         map[string]Node
	detectorSources  map[string]bool
	guardedEffectIDs []string
}

// indexSemanticDag builds the index and reports write-side nodes the contract
// never declared as effects.
func indexSemanticDag(wf *Workflow, contract *RecoveryContract, push func(Issue)) semanticDagIndex {
	semantic := contract.Failure.Semantic
	index := semanticDagIndex{nodeByID: map[string]Node{}, detectorSources: map[string]bool{}}
	for _, node := range wf.Nodes {
		index.nodeByID[node.ID] = node
	}
	for _, detector := range semantic.Detectors {
		index.detectorSources[detector.SourceNodeID] = true
	}

	declaredEffects := map[string]bool{}
	for _, effect := range contract.Effects {
		declaredEffects[effect.NodeID] = true
	}
	var actualEffects []string
	for _, node := range wf.Nodes {
		if isSensitiveAction(node, ReadinessOptions{}) {
			actualEffects = append(actualEffects, node.ID)
			if !declaredEffects[node.ID] {
				push(Issue{Code: "semantic_effect_not_declared", NodeID: node.ID,
					Message: "Write-side node \"" + node.ID + "\" must be declared in recovery.contract.effects before semantic quarantine can make a pre-effect guarantee"})
			}
		}
	}
	guardedEffects := map[string]bool{}
	for id := range declaredEffects {
		guardedEffects[id] = true
	}
	for _, id := range actualEffects {
		guardedEffects[id] = true
	}
	index.guardedEffectIDs = make([]string, 0, len(guardedEffects))
	for id := range guardedEffects {
		index.guardedEffectIDs = append(index.guardedEffectIDs, id)
	}
	slices.Sort(index.guardedEffectIDs)
	return index
}

// validateSemanticDetectors checks every detector's source node, expression
// and, for quarantine detectors, that it runs before every guarded effect.
func validateSemanticDetectors(wf *Workflow, contract *RecoveryContract, index semanticDagIndex, validExpression ExpressionValidator, push func(Issue)) {
	semantic := contract.Failure.Semantic
	for _, detector := range semantic.Detectors {
		sourceNode, known := index.nodeByID[detector.SourceNodeID]
		switch {
		case !known:
			push(Issue{Code: "semantic_detector_unknown_source", NodeID: detector.SourceNodeID,
				Message: "Semantic detector \"" + detector.ID + "\" references an unknown source node: " + detector.SourceNodeID})
		case deferredCompletionNodeTypes[sourceNode.Type]:
			push(Issue{Code: "semantic_detector_deferred_source", NodeID: detector.SourceNodeID,
				Message: "Semantic detector \"" + detector.ID + "\" cannot target deferred-completion node \"" + detector.SourceNodeID + "\""})
		case detector.Action == "quarantine" && (sourceNode.Type == "router" || sourceNode.Type == "router_llm"):
			push(Issue{Code: "semantic_quarantine_router_source", NodeID: detector.SourceNodeID,
				Message: "Quarantine detector \"" + detector.ID + "\" cannot target a router because routing choices are persisted before operator replacement"})
		}
		if detector.Kind == "expression" && validExpression != nil {
			if valid, message := validExpression(detector.PassWhen); !valid {
				if message == "" {
					message = "Semantic detector \"" + detector.ID + "\" has an invalid expression"
				}
				push(Issue{Code: "semantic_detector_invalid_expression", NodeID: detector.SourceNodeID, Message: message})
			}
		}
		// Detectors run on the run's own values, with no catalog behind them.
		if detector.Kind == "expression" && grammarCallPattern.MatchString(quotedLiteralPattern.ReplaceAllString(detector.PassWhen, "")) {
			push(Issue{Code: "semantic_detector_invalid_expression", NodeID: detector.SourceNodeID,
				Message: "Semantic detector \"" + detector.ID + "\" cannot use catalog() or coalesce() in passWhen; read the value in an earlier step and compare its output"})
		}
		if detector.Action != "quarantine" {
			continue
		}
		// Reachability depends only on this detector source, not on the target
		// effect. Traverse once per detector instead of once per detector/effect
		// pair; V2 permits up to 50 detectors and 100 declared effects.
		reachable := reachableNodesWithout(wf, detector.SourceNodeID)
		for _, effectNodeID := range index.guardedEffectIDs {
			if detector.SourceNodeID == effectNodeID ||
				reachable[effectNodeID] {
				push(Issue{Code: "semantic_detector_does_not_guard_effect", NodeID: effectNodeID,
					Message: "Quarantine detector \"" + detector.ID + "\" must run on every path before recovery effect node \"" + effectNodeID + "\""})
			}
		}
	}
}

// validateSemanticFixtures checks every evaluation fixture names a source
// node that exists and carries a detector.
func validateSemanticFixtures(contract *RecoveryContract, index semanticDagIndex, push func(Issue)) {
	semantic := contract.Failure.Semantic
	for _, fixture := range semantic.EvaluationFixtures {
		if index.nodeByID[fixture.SourceNodeID].ID == "" {
			push(Issue{Code: "semantic_fixture_unknown_source", NodeID: fixture.SourceNodeID,
				Message: "Semantic evaluation fixture \"" + fixture.ID + "\" references an unknown source node: " + fixture.SourceNodeID})
		} else if !index.detectorSources[fixture.SourceNodeID] {
			push(Issue{Code: "semantic_fixture_without_detector", NodeID: fixture.SourceNodeID,
				Message: "Semantic evaluation fixture \"" + fixture.ID + "\" has no detector on source node \"" + fixture.SourceNodeID + "\""})
		}
	}
}

// validateSemanticReplay replays the fixtures with the runtime evaluator and
// requires a passing and a violating fixture per detector.
func validateSemanticReplay(contract *RecoveryContract, replayFixtures SemanticFixtureEvaluator, push func(Issue)) {
	semantic := contract.Failure.Semantic
	if replayFixtures == nil {
		return
	}
	outcomes := replayFixtures(contract)
	for _, outcome := range outcomes {
		if !outcome.Passed {
			push(Issue{Code: "semantic_fixture_mismatch", NodeID: outcome.SourceNodeID,
				Message: "Semantic evaluation fixture \"" + outcome.ID + "\" expected " + outcome.Expected + " but evaluated as " + outcome.Actual})
		}
	}
	for _, detector := range semantic.Detectors {
		hasPass := false
		hasViolation := false
		for _, outcome := range outcomes {
			if outcome.SourceNodeID != detector.SourceNodeID {
				continue
			}
			if outcome.Expected == "pass" && outcome.Actual == "pass" {
				hasPass = true
			}
			if outcome.Expected == "violation" && slices.Contains(outcome.ViolationDetectorIDs, detector.ID) {
				hasViolation = true
			}
		}
		if !hasPass {
			push(Issue{Code: "semantic_detector_missing_pass_fixture", NodeID: detector.SourceNodeID,
				Message: "Semantic detector \"" + detector.ID + "\" requires a passing evaluation fixture for source node \"" + detector.SourceNodeID + "\""})
		}
		if !hasViolation {
			push(Issue{Code: "semantic_detector_missing_violation_fixture", NodeID: detector.SourceNodeID,
				Message: "Semantic detector \"" + detector.ID + "\" requires a violation fixture that exercises that detector"})
		}
	}
}

// validateSemanticContractDAG appends the contract-vs-DAG issues.
func validateSemanticContractDAG(wf *Workflow, validExpression ExpressionValidator, replayFixtures SemanticFixtureEvaluator, push func(Issue)) {
	if wf.Recovery == nil || wf.Recovery.Contract == nil || wf.Recovery.Contract.Version != "2" {
		return
	}
	contract := wf.Recovery.Contract
	index := indexSemanticDag(wf, contract, push)
	validateSemanticDetectors(wf, contract, index, validExpression, push)
	validateSemanticFixtures(contract, index, push)
	validateSemanticReplay(contract, replayFixtures, push)
}

// reachableNodesWithout returns every node still reachable from an original
// workflow root after removing excludedNodeID. Any guarded effect in the set
// is not dominated by the excluded detector and cannot truthfully promise
// pre-effect quarantine.
func reachableNodesWithout(wf *Workflow, excludedNodeID string) map[string]bool {
	incoming := map[string]bool{}
	for _, edge := range wf.Edges {
		incoming[edge.To] = true
	}
	outgoing := map[string][]string{}
	for _, edge := range wf.Edges {
		if edge.From == excludedNodeID || edge.To == excludedNodeID {
			continue
		}
		outgoing[edge.From] = append(outgoing[edge.From], edge.To)
	}
	var queue []string
	for _, node := range wf.Nodes {
		if !incoming[node.ID] && node.ID != excludedNodeID {
			queue = append(queue, node.ID)
		}
	}
	visited := map[string]bool{}
	for len(queue) > 0 {
		nodeID := queue[0]
		queue = queue[1:]
		if visited[nodeID] {
			continue
		}
		visited[nodeID] = true
		queue = append(queue, outgoing[nodeID]...)
	}
	return visited
}
