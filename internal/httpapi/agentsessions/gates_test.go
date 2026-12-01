package agentsessions

import "testing"

func TestGateHubSubscribeWakeAndUnsubscribe(t *testing.T) {
	hub := NewGateHub()
	ch1, unsub1 := hub.subscribe("gate-1")
	ch2, unsub2 := hub.subscribe("gate-1")
	other, unsubOther := hub.subscribe("gate-2")
	defer unsubOther()

	hub.wake("gate-1")
	select {
	case <-ch1:
	default:
		t.Fatal("ch1 did not wake")
	}
	select {
	case <-ch2:
	default:
		t.Fatal("ch2 did not wake")
	}
	select {
	case <-other:
		t.Fatal("unrelated gate woke")
	default:
	}
	unsub1()
	unsub2()
	hub.mu.Lock()
	_, stillPresent := hub.subs["gate-1"]
	hub.mu.Unlock()
	if stillPresent {
		t.Fatal("unsubscribed gate key leaked in map")
	}
}
