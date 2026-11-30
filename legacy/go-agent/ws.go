package main

import (
	"context"
	"encoding/json"
	"fmt"
	"log/slog"
	"net/http"
	"strings"
	"time"

	"github.com/coder/websocket"
)

// hubConn is the camera's single outbound websocket to the cloud hub
// (port of sudocam's WebsocketActor: reconnect forever, queue while down).
type hubConn struct {
	url    string
	token  string
	out    chan Envelope
	onRecv func(Envelope)
}

func newHubConn(serverURL, token string, onRecv func(Envelope)) *hubConn {
	u := strings.TrimRight(serverURL, "/") + "/api/ws"
	u = strings.Replace(u, "https://", "wss://", 1)
	u = strings.Replace(u, "http://", "ws://", 1)
	return &hubConn{url: u, token: token, out: make(chan Envelope, 64), onRecv: onRecv}
}

// Send queues a message; drops the oldest if the queue is full.
func (h *hubConn) Send(to, dataType string, data any) {
	raw, err := json.Marshal(data)
	if err != nil {
		slog.Error("marshal", "err", err)
		return
	}
	env := Envelope{To: to, DataType: dataType, Data: raw}
	for {
		select {
		case h.out <- env:
			return
		default:
			select {
			case <-h.out:
			default:
			}
		}
	}
}

func (h *hubConn) Run(ctx context.Context) {
	backoff := time.Second
	for ctx.Err() == nil {
		start := time.Now()
		err := h.session(ctx)
		if ctx.Err() != nil {
			return
		}
		if time.Since(start) > time.Minute {
			backoff = time.Second
		}
		slog.Warn("hub disconnected", "err", err, "retry_in", backoff)
		select {
		case <-ctx.Done():
			return
		case <-time.After(backoff):
		}
		backoff = min(backoff*2, 30*time.Second)
	}
}

func (h *hubConn) session(ctx context.Context) error {
	dialCtx, cancel := context.WithTimeout(ctx, 20*time.Second)
	defer cancel()
	c, res, err := websocket.Dial(dialCtx, h.url, &websocket.DialOptions{
		HTTPHeader: http.Header{"Authorization": {"Bearer " + h.token}},
	})
	if err != nil {
		if res != nil {
			return fmt.Errorf("dial: %w (HTTP %d)", err, res.StatusCode)
		}
		return fmt.Errorf("dial: %w", err)
	}
	defer c.CloseNow()
	c.SetReadLimit(1 << 20)
	slog.Info("hub connected", "url", h.url)

	sctx, stop := context.WithCancel(ctx)
	defer stop()

	errc := make(chan error, 2)
	go func() { // writer + keepalive
		ping := time.NewTicker(30 * time.Second)
		defer ping.Stop()
		for {
			select {
			case <-sctx.Done():
				errc <- sctx.Err()
				return
			case env := <-h.out:
				b, _ := json.Marshal(env)
				wctx, cancel := context.WithTimeout(sctx, 10*time.Second)
				err := c.Write(wctx, websocket.MessageText, b)
				cancel()
				if err != nil {
					errc <- fmt.Errorf("write: %w", err)
					return
				}
			case <-ping.C:
				b, _ := json.Marshal(Envelope{To: "server", DataType: "Ping", Data: json.RawMessage(`{}`)})
				wctx, cancel := context.WithTimeout(sctx, 10*time.Second)
				err := c.Write(wctx, websocket.MessageText, b)
				cancel()
				if err != nil {
					errc <- fmt.Errorf("ping: %w", err)
					return
				}
			}
		}
	}()
	go func() { // reader
		for {
			_, b, err := c.Read(sctx)
			if err != nil {
				errc <- fmt.Errorf("read: %w", err)
				return
			}
			var env Envelope
			if err := json.Unmarshal(b, &env); err != nil {
				slog.Debug("bad message", "err", err)
				continue
			}
			h.onRecv(env)
		}
	}()
	return <-errc
}
