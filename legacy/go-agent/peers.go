package main

import (
	"encoding/json"
	"log/slog"
	"os/exec"
	"strings"
	"sync"
	"sync/atomic"
	"time"

	"github.com/pion/ice/v4"
	"github.com/pion/interceptor"
	"github.com/pion/rtcp"
	"github.com/pion/webrtc/v4"
)

// peers manages one answering PeerConnection per viewer stream_id
// (port of sudocam's WebRTCActor + PeerConnectionActor).
type peers struct {
	api   *webrtc.API
	live  *liveSource
	hub   *hubConn
	ice   []webrtc.ICEServer
	mu    sync.Mutex
	conns map[string]*peer
}

type peer struct {
	id      string // stream_id
	to      string // viewer connection id
	pc      *webrtc.PeerConnection
	release func()

	mu        sync.Mutex
	answered  bool
	pendingTx []webrtc.ICECandidateInit // our candidates gathered before the answer was sent
	pendingRx []webrtc.ICECandidateInit // viewer candidates that arrived before the offer was applied
}

func newPeers(live *liveSource, hub *hubConn) (*peers, error) {
	m := &webrtc.MediaEngine{}
	if err := m.RegisterDefaultCodecs(); err != nil {
		return nil, err
	}
	ir := &interceptor.Registry{}
	if err := webrtc.RegisterDefaultInterceptors(m, ir); err != nil {
		return nil, err
	}
	se := webrtc.SettingEngine{}
	se.SetICEMulticastDNSMode(ice.MulticastDNSModeDisabled)
	se.SetNetworkTypes([]webrtc.NetworkType{webrtc.NetworkTypeUDP4})
	api := webrtc.NewAPI(webrtc.WithMediaEngine(m), webrtc.WithInterceptorRegistry(ir), webrtc.WithSettingEngine(se))
	return &peers{
		api:   api,
		live:  live,
		hub:   hub,
		ice:   []webrtc.ICEServer{{URLs: []string{"stun:stun.cloudflare.com:3478"}}},
		conns: map[string]*peer{},
	}, nil
}

// HandleWebrtc processes one signaling message from a viewer.
func (ps *peers) HandleWebrtc(from string, m Webrtc) {
	if strings.Contains(m.Data, `"candidate"`) && !strings.Contains(m.Data, `"sdp"`) {
		var c webrtc.ICECandidateInit
		if err := json.Unmarshal([]byte(m.Data), &c); err != nil {
			return
		}
		ps.mu.Lock()
		p := ps.conns[m.StreamID]
		ps.mu.Unlock()
		if p != nil {
			p.addRemoteCandidate(c)
		}
		return
	}

	var sd webrtc.SessionDescription
	if err := json.Unmarshal([]byte(m.Data), &sd); err != nil || sd.Type != webrtc.SDPTypeOffer {
		slog.Warn("ignoring non-offer SDP", "stream", m.StreamID, "err", err)
		return
	}
	ps.close(m.StreamID) // renegotiation = fresh connection
	if err := ps.answer(from, m.StreamID, sd); err != nil {
		slog.Error("answer failed", "stream", m.StreamID, "err", err)
		ps.close(m.StreamID)
	}
}

func (ps *peers) answer(to, streamID string, offer webrtc.SessionDescription) error {
	pc, err := ps.api.NewPeerConnection(webrtc.Configuration{ICEServers: ps.ice})
	if err != nil {
		return err
	}
	p := &peer{id: streamID, to: to, pc: pc}
	ps.mu.Lock()
	ps.conns[streamID] = p
	ps.mu.Unlock()
	log := slog.With("stream", streamID)

	pc.OnICECandidate(func(c *webrtc.ICECandidate) {
		if c == nil {
			return
		}
		init := c.ToJSON()
		p.mu.Lock()
		if !p.answered {
			p.pendingTx = append(p.pendingTx, init)
			p.mu.Unlock()
			return
		}
		p.mu.Unlock()
		ps.sendSignal(p, init)
	})

	var connected atomic.Bool
	pc.OnConnectionStateChange(func(s webrtc.PeerConnectionState) {
		log.Info("viewer state", "state", s.String())
		switch s {
		case webrtc.PeerConnectionStateConnected:
			if connected.CompareAndSwap(false, true) {
				rel := ps.live.Acquire()
				p.mu.Lock()
				p.release = rel
				p.mu.Unlock()
				requestIDR(ps.live.idrChannel)
			}
		case webrtc.PeerConnectionStateFailed, webrtc.PeerConnectionStateClosed, webrtc.PeerConnectionStateDisconnected:
			go ps.close(streamID)
		}
	})

	pc.OnDataChannel(func(dc *webrtc.DataChannel) {
		log.Debug("data channel", "label", dc.Label())
		if dc.Label() == "movement" {
			dc.OnMessage(func(msg webrtc.DataChannelMessage) {
				var cmd WebrtcCameraCommand
				if err := json.Unmarshal(msg.Data, &cmd); err == nil {
					handleCommand(cmd)
				}
			})
		}
	})

	if err := pc.SetRemoteDescription(offer); err != nil {
		return err
	}

	// AddTrack reuses the viewer's first offered (recvonly) video transceiver.
	sender, err := pc.AddTrack(ps.live.Video)
	if err != nil {
		return err
	}
	go readRTCP(sender, ps.live.idrChannel)

	ans, err := pc.CreateAnswer(nil)
	if err != nil {
		return err
	}
	if err := pc.SetLocalDescription(ans); err != nil {
		return err
	}
	b, _ := json.Marshal(pc.LocalDescription())
	ps.hub.Send(to, "Webrtc", Webrtc{StreamID: streamID, Data: string(b)})

	p.mu.Lock()
	p.answered = true
	tx, rx := p.pendingTx, p.pendingRx
	p.pendingTx, p.pendingRx = nil, nil
	p.mu.Unlock()
	for _, c := range tx {
		ps.sendSignal(p, c)
	}
	for _, c := range rx {
		_ = pc.AddICECandidate(c)
	}
	log.Info("answered viewer", "to", to)

	// Give up on viewers that never connect.
	time.AfterFunc(30*time.Second, func() {
		if !connected.Load() {
			ps.close(streamID)
		}
	})
	return nil
}

func (p *peer) addRemoteCandidate(c webrtc.ICECandidateInit) {
	p.mu.Lock()
	if !p.answered {
		p.pendingRx = append(p.pendingRx, c)
		p.mu.Unlock()
		return
	}
	p.mu.Unlock()
	_ = p.pc.AddICECandidate(c)
}

func (ps *peers) sendSignal(p *peer, c webrtc.ICECandidateInit) {
	b, _ := json.Marshal(c)
	ps.hub.Send(p.to, "Webrtc", Webrtc{StreamID: p.id, Data: string(b)})
}

func (ps *peers) close(streamID string) {
	ps.mu.Lock()
	p := ps.conns[streamID]
	delete(ps.conns, streamID)
	ps.mu.Unlock()
	if p == nil {
		return
	}
	p.mu.Lock()
	rel := p.release
	p.release = nil
	p.mu.Unlock()
	if rel != nil {
		rel()
	}
	_ = p.pc.Close()
}

// readRTCP drains RTCP (needed for NACK/interceptors) and turns PLI/FIR
// into an encoder keyframe request.
func readRTCP(s *webrtc.RTPSender, idrChannel string) {
	for {
		pkts, _, err := s.ReadRTCP()
		if err != nil {
			return
		}
		for _, pkt := range pkts {
			switch pkt.(type) {
			case *rtcp.PictureLossIndication, *rtcp.FullIntraRequest:
				requestIDR(idrChannel)
			}
		}
	}
}

var lastIDR atomic.Int64

// requestIDR asks raptor's video daemon for a keyframe, at most once a second.
func requestIDR(channel string) {
	now := time.Now().UnixMilli()
	prev := lastIDR.Load()
	if now-prev < 1000 || !lastIDR.CompareAndSwap(prev, now) {
		return
	}
	go func() {
		if out, err := exec.Command("raptorctl", "rvd", "request-idr", channel).CombinedOutput(); err != nil {
			slog.Debug("request-idr failed", "err", err, "out", string(out))
		}
	}()
}

// handleCommand applies a movement-channel command. PTZ/IR are wired to
// thingino's tools in a later step; logged for now.
func handleCommand(cmd WebrtcCameraCommand) {
	slog.Info("camera command (not yet wired)", "pan", cmd.Pan, "tilt", cmd.Tilt, "night_vision", cmd.NightVision)
}

func redact(u string) string {
	if i := strings.Index(u, "@"); i > 0 {
		if j := strings.Index(u, "://"); j > 0 && j < i {
			return u[:j+3] + "***" + u[i:]
		}
	}
	return u
}
