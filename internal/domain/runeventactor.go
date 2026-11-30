package domain

import "strings"

// Who wrote a run event, beyond the decision requester kinds: an agent or
// multi-agent step of the run itself, and Janusly AI.
const (
	ActorAgentStep = "agent_step"
	ActorAI        = "ai"
)

// RunEventActorKinds is the vocabulary of run event and run activity actors.
var RunEventActorKinds = []string{ActorPerson, ActorAgent, ActorAgentStep, ActorAI, ActorSystem}

// Stored actor ids the engine writes itself.
const (
	EngineActorID    = "system:engine"
	JanuslyAIActorID = "ai:janusly"
	agentStepPrefix  = "agent-step:"
)

// AgentStepActorID names the agent step nodeID of the run as an actor.
func AgentStepActorID(nodeID string) string { return agentStepPrefix + nodeID }

// RunEventActorKindOf classifies a stored run event actor id.
func RunEventActorKindOf(id string) string {
	switch {
	case strings.HasPrefix(id, agentStepPrefix):
		return ActorAgentStep
	case strings.HasPrefix(id, "ai:"):
		return ActorAI
	}
	return ActorKindOf(id)
}

// ServiceTokenActor is how a service token is shown: its stored suffix is
// part of the credential and never leaves the server.
const ServiceTokenActor = "service-token"

// PublicRunEventActorID is the id a reader may see for a stored actor.
func PublicRunEventActorID(id string) string {
	if strings.HasPrefix(id, ServiceTokenActor+":") {
		return ServiceTokenActor
	}
	return id
}

// RunEventActorID is who acted, or the engine when no one is named.
func RunEventActorID(id string) string {
	if id == "" {
		return EngineActorID
	}
	return id
}

// Run activity kinds: an MCP call that named the run, and an Ask answer.
const (
	RunActivityMCPCall   = "mcp_call"
	RunActivityAskAnswer = "ask_answer"
)

var RunActivityKinds = []string{RunActivityMCPCall, RunActivityAskAnswer}
