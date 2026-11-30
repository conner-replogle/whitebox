package main

import (
	"context"
	"errors"
	"io"
	"log/slog"
	"sync"
	"time"

	"github.com/bluenviron/mediacommon/v2/pkg/codecs/h264"
	"github.com/pion/webrtc/v4"
	"github.com/pion/webrtc/v4/pkg/media"
)

// liveSource owns the single shared live video track that every viewer's
// PeerConnection sends (as in sudocam's WebRTCActor). The RTSP reader only
// runs while at least one viewer is attached.
type liveSource struct {
	rtspURL    string
	idrChannel string
	Video      *webrtc.TrackLocalStaticSample

	mu      sync.Mutex
	viewers int
	cancel  context.CancelFunc
	lastPTS int64
}

func newLiveSource(rtspURL, idrChannel string) (*liveSource, error) {
	// Stream id "sudocam" matches what the hermes UI maps to the live view.
	v, err := webrtc.NewTrackLocalStaticSample(webrtc.RTPCodecCapability{MimeType: webrtc.MimeTypeH264}, "video", "sudocam")
	if err != nil {
		return nil, err
	}
	return &liveSource{rtspURL: rtspURL, idrChannel: idrChannel, Video: v}, nil
}

// Acquire registers a viewer, starting the source if needed. Call the
// returned func exactly once to release.
func (l *liveSource) Acquire() (release func()) {
	l.mu.Lock()
	defer l.mu.Unlock()
	l.viewers++
	if l.viewers == 1 {
		ctx, cancel := context.WithCancel(context.Background())
		l.cancel = cancel
		go l.run(ctx)
	} else {
		requestIDR(l.idrChannel)
	}
	var once sync.Once
	return func() {
		once.Do(func() {
			l.mu.Lock()
			defer l.mu.Unlock()
			l.viewers--
			if l.viewers == 0 && l.cancel != nil {
				l.cancel()
				l.cancel = nil
			}
		})
	}
}

func (l *liveSource) Viewers() int {
	l.mu.Lock()
	defer l.mu.Unlock()
	return l.viewers
}

func (l *liveSource) run(ctx context.Context) {
	slog.Info("live source starting", "rtsp", redact(l.rtspURL))
	for ctx.Err() == nil {
		l.lastPTS = 0
		err := readRTSP(ctx, l.rtspURL, l.write)
		if ctx.Err() != nil {
			break
		}
		slog.Warn("rtsp ended, retrying", "err", err)
		select {
		case <-ctx.Done():
		case <-time.After(2 * time.Second):
		}
	}
	slog.Info("live source stopped")
}

func (l *liveSource) write(au AccessUnit) {
	dur := time.Second / 30
	if l.lastPTS != 0 && au.PTS > l.lastPTS {
		dur = time.Duration(au.PTS-l.lastPTS) * time.Second / 90000
	}
	l.lastPTS = au.PTS
	buf, err := h264.AnnexB(au.NALUs).Marshal()
	if err != nil {
		return
	}
	if err := l.Video.WriteSample(media.Sample{Data: buf, Duration: dur}); err != nil && !errors.Is(err, io.ErrClosedPipe) {
		slog.Debug("write sample", "err", err)
	}
}
