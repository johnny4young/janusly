// Package pglisten owns hijacked PostgreSQL LISTEN/NOTIFY connection loops
// with periodic keepalive Ping liveness checks and bounded connection close.
package pglisten

import (
	"context"
	"errors"
	"fmt"
	"time"

	"github.com/jackc/pgx/v5/pgxpool"
)

const (
	defaultPingInterval   = 90 * time.Second
	defaultCloseTimeout   = 2 * time.Second
	defaultReconnectDelay = time.Second
)

// Options configures one supervised PostgreSQL LISTEN loop.
type Options struct {
	Channels       []string
	PingInterval   time.Duration
	CloseTimeout   time.Duration
	ReconnectDelay time.Duration
	OnConnected    func(bool)
	OnReady        func()
	OnError        func(error)
	OnNotification func(channel, payload string)
}

func (o Options) pingInterval() time.Duration {
	if o.PingInterval > 0 {
		return o.PingInterval
	}
	return defaultPingInterval
}

func (o Options) closeTimeout() time.Duration {
	if o.CloseTimeout > 0 {
		return o.CloseTimeout
	}
	return defaultCloseTimeout
}

func (o Options) reconnectDelay() time.Duration {
	if o.ReconnectDelay > 0 {
		return o.ReconnectDelay
	}
	return defaultReconnectDelay
}

// Run maintains a hijacked LISTEN connection until ctx is canceled.
// Idle connections are probed periodically with Ping so half-open sockets
// behind cloud load balancers or NAT reapers reconnect promptly, and closing
// a dead connection is always bounded so shutdown never stalls.
func Run(ctx context.Context, pool *pgxpool.Pool, opts Options) {
	if len(opts.Channels) == 0 || pool == nil {
		return
	}
	for {
		if ctx.Err() != nil {
			return
		}
		err := listenOnce(ctx, pool, opts)
		if err != nil && ctx.Err() == nil && opts.OnError != nil {
			opts.OnError(err)
		}
		if ctx.Err() != nil {
			return
		}
		select {
		case <-time.After(opts.reconnectDelay()):
		case <-ctx.Done():
			return
		}
	}
}

func listenOnce(ctx context.Context, pool *pgxpool.Pool, opts Options) error {
	pooled, err := pool.Acquire(ctx)
	if err != nil {
		return fmt.Errorf("acquire listen connection: %w", err)
	}
	conn := pooled.Hijack()
	defer func() {
		closeCtx, cancelClose := context.WithTimeout(context.Background(), opts.closeTimeout())
		_ = conn.Close(closeCtx)
		cancelClose()
	}()

	for _, channel := range opts.Channels {
		if _, err := conn.Exec(ctx, "listen "+channel); err != nil {
			return fmt.Errorf("listen %s: %w", channel, err)
		}
	}
	if opts.OnConnected != nil {
		opts.OnConnected(true)
		defer opts.OnConnected(false)
	}
	if opts.OnReady != nil {
		opts.OnReady()
	}

	pingInterval := opts.pingInterval()
	closeTimeout := opts.closeTimeout()
	for {
		waitCtx, cancelWait := context.WithTimeout(ctx, pingInterval)
		notification, waitErr := conn.WaitForNotification(waitCtx)
		cancelWait()
		if waitErr != nil {
			if errors.Is(waitErr, context.DeadlineExceeded) && ctx.Err() == nil {
				pingCtx, cancelPing := context.WithTimeout(ctx, closeTimeout)
				pingErr := conn.Ping(pingCtx)
				cancelPing()
				if pingErr == nil {
					continue
				}
				return fmt.Errorf("listen keepalive ping: %w", pingErr)
			}
			if errors.Is(waitErr, context.Canceled) {
				return nil
			}
			return fmt.Errorf("wait for notification: %w", waitErr)
		}
		if opts.OnNotification != nil {
			opts.OnNotification(notification.Channel, notification.Payload)
		}
	}
}
