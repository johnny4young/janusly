package domain

import "testing"

func TestRunEventActorKindOf(t *testing.T) {
	for id, want := range map[string]string{
		"user-1": ActorPerson, "agent:ops": ActorAgent, AgentStepActorID("triage"): ActorAgentStep,
		JanuslyAIActorID: ActorAI, EngineActorID: ActorSystem, "system:scheduler": ActorSystem,
		"service-token:ab12": ActorSystem, RunEventActorID(""): ActorSystem, StdioOperatorActorID: ActorSystem,
	} {
		if got := RunEventActorKindOf(id); got != want {
			t.Fatalf("%q: %s, want %s", id, got, want)
		}
	}
	if got := PublicRunEventActorID("service-token:ab12"); got != ServiceTokenActor {
		t.Fatalf("a service token's suffix must not be shown: %q", got)
	}
	if got := PublicRunEventActorID("agent:ops"); got != "agent:ops" {
		t.Fatalf("other ids pass through: %q", got)
	}
}
