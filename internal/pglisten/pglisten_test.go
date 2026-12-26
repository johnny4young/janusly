package pglisten

import (
	"context"
	"testing"
	"time"
)

func TestOptionsDefaults(t *testing.T) {
	var opts Options
	if opts.pingInterval() != defaultPingInterval {
		t.Fatalf("pingInterval = %v, want %v", opts.pingInterval(), defaultPingInterval)
	}
	if opts.closeTimeout() != defaultCloseTimeout {
		t.Fatalf("closeTimeout = %v, want %v", opts.closeTimeout(), defaultCloseTimeout)
	}
	if opts.reconnectDelay() != defaultReconnectDelay {
		t.Fatalf("reconnectDelay = %v, want %v", opts.reconnectDelay(), defaultReconnectDelay)
	}
	custom := Options{
		PingInterval:   5 * time.Second,
		CloseTimeout:   time.Second,
		ReconnectDelay: 250 * time.Millisecond,
	}
	if custom.pingInterval() != 5*time.Second || custom.closeTimeout() != time.Second || custom.reconnectDelay() != 250*time.Millisecond {
		t.Fatal("custom option durations were not preserved")
	}
}

func TestRunReturnsImmediatelyOnCanceledOrEmpty(t *testing.T) {
	Run(t.Context(), nil, Options{Channels: []string{"test"}})
	ctx, cancel := context.WithCancel(t.Context())
	cancel()
	Run(ctx, nil, Options{Channels: []string{"test"}})
}
