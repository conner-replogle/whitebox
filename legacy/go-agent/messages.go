package main

import "encoding/json"

// Wire types ported from sudocam packages/messages (origin/hermes), kept
// JSON-compatible so the hermes UI can be brought over later.

// Envelope is sudocam's Message/IncomingMessage: {to, from, data_type, data}.
type Envelope struct {
	To       string          `json:"to"`
	From     string          `json:"from,omitempty"`
	DataType string          `json:"data_type"`
	Data     json.RawMessage `json:"data"`
}

// Webrtc carries an SDP (JSON RTCSessionDescriptionInit) or a trickled ICE
// candidate (JSON RTCIceCandidateInit) for one viewer stream.
type Webrtc struct {
	StreamID string `json:"stream_id"`
	Data     string `json:"data"`
}

// WebrtcCameraCommand arrives on the "movement" data channel.
type WebrtcCameraCommand struct {
	NightVision *bool `json:"night_vision,omitempty"`
	Pan         *int  `json:"pan,omitempty"`
	Tilt        *int  `json:"tilt,omitempty"`
}
