// whitebox-agent: the camera side of whitebox on a Wyze Cam Pan v3 (thingino).
// Holds one outbound websocket to the cloud hub and answers WebRTC offers from
// viewers peer-to-peer, sending live H.264 read from raptor's local RTSP.
package main

import (
	"context"
	"encoding/json"
	"flag"
	"log/slog"
	"os"
	"os/signal"
	"strings"
	"syscall"
)

func main() {
	var (
		server, rtspURL, idrChannel, tokenFile string
		debug                                  bool
	)
	flag.StringVar(&server, "server", os.Getenv("WHITEBOX_SERVER"), "cloud base URL, e.g. https://whitebox-cloud.<acct>.workers.dev")
	flag.StringVar(&rtspURL, "rtsp", "rtsp://thingino:thingino@127.0.0.1:554/ch0", "local RTSP source")
	flag.StringVar(&idrChannel, "idr-channel", "0", "raptor encoder channel for keyframe requests")
	flag.StringVar(&tokenFile, "token-file", "/etc/whitebox/token", "file containing the camera token")
	flag.BoolVar(&debug, "debug", false, "debug logging")
	flag.Parse()

	level := slog.LevelInfo
	if debug {
		level = slog.LevelDebug
	}
	slog.SetDefault(slog.New(slog.NewTextHandler(os.Stdout, &slog.HandlerOptions{Level: level})))

	token := os.Getenv("WHITEBOX_TOKEN")
	if token == "" {
		b, err := os.ReadFile(tokenFile)
		if err != nil {
			slog.Error("no token: set WHITEBOX_TOKEN or -token-file", "err", err)
			os.Exit(2)
		}
		token = strings.TrimSpace(string(b))
	}
	if server == "" {
		slog.Error("missing -server")
		os.Exit(2)
	}

	ctx, stop := signal.NotifyContext(context.Background(), syscall.SIGINT, syscall.SIGTERM)
	defer stop()

	live, err := newLiveSource(rtspURL, idrChannel)
	if err != nil {
		slog.Error("live source", "err", err)
		os.Exit(1)
	}

	var ps *peers
	hub := newHubConn(server, token, func(env Envelope) {
		switch env.DataType {
		case "Webrtc":
			var m Webrtc
			if err := json.Unmarshal(env.Data, &m); err == nil {
				ps.HandleWebrtc(env.From, m)
			}
		case "Pong", "CameraList":
		default:
			slog.Debug("unhandled message", "type", env.DataType, "from", env.From)
		}
	})
	if ps, err = newPeers(live, hub); err != nil {
		slog.Error("webrtc", "err", err)
		os.Exit(1)
	}

	slog.Info("whitebox-agent starting", "server", server)
	hub.Run(ctx)
	slog.Info("bye")
}
