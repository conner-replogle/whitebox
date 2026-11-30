package main

import (
	"context"
	"errors"
	"fmt"
	"log/slog"
	"time"

	"github.com/bluenviron/gortsplib/v5"
	"github.com/bluenviron/gortsplib/v5/pkg/base"
	"github.com/bluenviron/gortsplib/v5/pkg/format"
	"github.com/bluenviron/gortsplib/v5/pkg/format/rtph264"
	"github.com/bluenviron/mediacommon/v2/pkg/codecs/h264"
	"github.com/pion/rtp"
)

// AccessUnit is one H.264 frame (all NALUs of a picture) with its
// presentation time in 90 kHz units.
type AccessUnit struct {
	NALUs [][]byte
	PTS   int64
	IsKey bool
}

// readRTSP pulls H.264 from an RTSP URL (raptor's rsd on the camera) and calls
// onAU for every complete access unit, starting at the first keyframe.
// SPS/PPS are prepended to every keyframe so a decoder can join at any IDR.
// Returns when ctx is cancelled or the stream fails.
func readRTSP(ctx context.Context, rawURL string, onAU func(AccessUnit)) error {
	u, err := base.ParseURL(rawURL)
	if err != nil {
		return fmt.Errorf("rtsp url: %w", err)
	}
	tcp := gortsplib.ProtocolTCP
	c := gortsplib.Client{
		Scheme:      u.Scheme,
		Host:        u.Host,
		Protocol:    &tcp, // loopback: TCP interleaved, no UDP port juggling
		ReadTimeout: 10 * time.Second,
	}
	if err := c.Start(); err != nil {
		return fmt.Errorf("rtsp start: %w", err)
	}
	defer c.Close()

	desc, _, err := c.Describe(u)
	if err != nil {
		return fmt.Errorf("rtsp describe: %w", err)
	}
	var forma *format.H264
	medi := desc.FindFormat(&forma)
	if medi == nil {
		return errors.New("rtsp: no H.264 track")
	}
	dec, err := forma.CreateDecoder()
	if err != nil {
		return err
	}
	if _, err := c.Setup(desc.BaseURL, medi, 0, 0); err != nil {
		return fmt.Errorf("rtsp setup: %w", err)
	}

	sps, pps := forma.SPS, forma.PPS
	started := false
	c.OnPacketRTP(medi, forma, func(pkt *rtp.Packet) {
		pts, ok := c.PacketPTS(medi, pkt)
		if !ok {
			return
		}
		au, err := dec.Decode(pkt)
		if err != nil {
			if !errors.Is(err, rtph264.ErrNonStartingPacketAndNoPrevious) && !errors.Is(err, rtph264.ErrMorePacketsNeeded) {
				slog.Debug("rtp decode", "err", err)
			}
			return
		}

		// Track the latest parameter sets seen in-band.
		hasSPS, hasPPS := false, false
		for _, n := range au {
			if len(n) == 0 {
				continue
			}
			switch h264.NALUType(n[0] & 0x1f) {
			case h264.NALUTypeSPS:
				sps, hasSPS = n, true
			case h264.NALUTypePPS:
				pps, hasPPS = n, true
			}
		}

		key := h264.IsRandomAccess(au)
		if !started {
			if !key {
				return
			}
			started = true
			slog.Info("rtsp: first keyframe", "url", u.Host+u.Path)
		}
		if key && sps != nil && pps != nil {
			pre := make([][]byte, 0, 2)
			if !hasSPS {
				pre = append(pre, sps)
			}
			if !hasPPS {
				pre = append(pre, pps)
			}
			if len(pre) > 0 {
				au = append(pre, au...)
			}
		}
		onAU(AccessUnit{NALUs: au, PTS: pts, IsKey: key})
	})

	if _, err := c.Play(nil); err != nil {
		return fmt.Errorf("rtsp play: %w", err)
	}

	done := make(chan error, 1)
	go func() { done <- c.Wait() }()
	select {
	case <-ctx.Done():
		return ctx.Err()
	case err := <-done:
		return fmt.Errorf("rtsp: %w", err)
	}
}
