// Package ws implements a minimal, auditable RFC 6455 WebSocket server using
// only the Go standard library (zero third-party dependencies).
package ws

import (
	"bufio"
	"crypto/sha1"
	"encoding/base64"
	"encoding/binary"
	"errors"
	"fmt"
	"io"
	"net"
	"net/http"
	"strings"
	"sync"
)

const (
	OpContinuation = 0x0
	OpText         = 0x1
	OpBinary       = 0x2
	OpClose        = 0x8
	OpPing         = 0x9
	OpPong         = 0xA

	wsGUID = "258EAFA5-E914-47DA-95CA-C5AB0DC85B11"

	// MaxFramePayload caps incoming WS frames to accommodate 64 KiB ciphertext
	// plus base64 expansion and GPTF outer JSON envelope overhead.
	MaxFramePayload = 256 * 1024
)

// Conn represents an upgraded server-side RFC 6455 WebSocket connection.
type Conn struct {
	nc      net.Conn
	br      *bufio.Reader
	writeMu sync.Mutex
	closed  bool
}

// Upgrade performs an RFC 6455 HTTP -> WebSocket handshake.
func Upgrade(w http.ResponseWriter, r *http.Request) (*Conn, error) {
	if !strings.EqualFold(r.Header.Get("Upgrade"), "websocket") {
		return nil, errors.New("missing Upgrade: websocket header")
	}
	key := strings.TrimSpace(r.Header.Get("Sec-WebSocket-Key"))
	if key == "" {
		return nil, errors.New("missing Sec-WebSocket-Key header")
	}
	hj, ok := w.(http.Hijacker)
	if !ok {
		return nil, errors.New("response writer does not support hijacking")
	}
	nc, rw, err := hj.Hijack()
	if err != nil {
		return nil, fmt.Errorf("hijack failed: %w", err)
	}

	h := sha1.New()
	_, _ = h.Write([]byte(key + wsGUID))
	accept := base64.StdEncoding.EncodeToString(h.Sum(nil))

	resp := "HTTP/1.1 101 Switching Protocols\r\n" +
		"Upgrade: websocket\r\n" +
		"Connection: Upgrade\r\n" +
		"Sec-WebSocket-Accept: " + accept + "\r\n\r\n"
	if _, err := rw.WriteString(resp); err != nil {
		_ = nc.Close()
		return nil, err
	}
	if err := rw.Flush(); err != nil {
		_ = nc.Close()
		return nil, err
	}
	return &Conn{nc: nc, br: rw.Reader}, nil
}

// ReadMessage reads the next complete text/binary message, transparently
// answering Ping frames and returning io.EOF on Close.
func (c *Conn) ReadMessage() (opcode byte, payload []byte, err error) {
	var msgOp byte
	var acc []byte
	for {
		fin, op, data, err := c.readFrame()
		if err != nil {
			return 0, nil, err
		}
		switch op {
		case OpPing:
			_ = c.WriteControl(OpPong, data)
			continue
		case OpPong:
			continue
		case OpClose:
			_ = c.WriteControl(OpClose, nil)
			return OpClose, data, io.EOF
		case OpText, OpBinary:
			if msgOp != 0 {
				return 0, nil, errors.New("unexpected new data frame during fragmentation")
			}
			msgOp = op
			acc = append(acc, data...)
			if len(acc) > MaxFramePayload {
				return 0, nil, errors.New("message exceeds max payload")
			}
			if fin {
				return msgOp, acc, nil
			}
		case OpContinuation:
			if msgOp == 0 {
				return 0, nil, errors.New("unexpected continuation frame")
			}
			acc = append(acc, data...)
			if len(acc) > MaxFramePayload {
				return 0, nil, errors.New("message exceeds max payload")
			}
			if fin {
				return msgOp, acc, nil
			}
		default:
			return 0, nil, fmt.Errorf("unsupported websocket opcode %d", op)
		}
	}
}

func (c *Conn) readFrame() (fin bool, opcode byte, payload []byte, err error) {
	var hdr [2]byte
	if _, err = io.ReadFull(c.br, hdr[:]); err != nil {
		return false, 0, nil, err
	}
	fin = (hdr[0] & 0x80) != 0
	opcode = hdr[0] & 0x0F
	masked := (hdr[1] & 0x80) != 0
	length := uint64(hdr[1] & 0x7F)

	switch length {
	case 126:
		var ext [2]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return false, 0, nil, err
		}
		length = uint64(binary.BigEndian.Uint16(ext[:]))
	case 127:
		var ext [8]byte
		if _, err = io.ReadFull(c.br, ext[:]); err != nil {
			return false, 0, nil, err
		}
		length = binary.BigEndian.Uint64(ext[:])
	}
	if length > MaxFramePayload {
		return false, 0, nil, errors.New("websocket frame exceeds max payload")
	}

	var maskKey [4]byte
	if masked {
		if _, err = io.ReadFull(c.br, maskKey[:]); err != nil {
			return false, 0, nil, err
		}
	}

	payload = make([]byte, length)
	if length > 0 {
		if _, err = io.ReadFull(c.br, payload); err != nil {
			return false, 0, nil, err
		}
		if masked {
			for i := range payload {
				payload[i] ^= maskKey[i%4]
			}
		}
	}
	return fin, opcode, payload, nil
}

// WriteText sends an unmasked server-to-client UTF-8 text frame.
func (c *Conn) WriteText(data []byte) error {
	return c.writeFrame(OpText, data)
}

// WriteControl sends an unmasked control frame (Ping, Pong, or Close).
func (c *Conn) WriteControl(opcode byte, data []byte) error {
	return c.writeFrame(opcode, data)
}

// CloseWithCode sends an RFC 6455 Close frame with the given 16-bit status code
// (e.g. 4003 for device revocation) and closes the underlying TCP connection.
func (c *Conn) CloseWithCode(code uint16, reason string) error {
	if len(reason) > 120 {
		reason = reason[:120]
	}
	payload := make([]byte, 2+len(reason))
	binary.BigEndian.PutUint16(payload[:2], code)
	copy(payload[2:], reason)

	c.writeMu.Lock()
	if !c.closed {
		_ = c.writeFrameLocked(OpClose, payload)
		c.closed = true
	}
	c.writeMu.Unlock()
	return c.nc.Close()
}

// Close closes the underlying connection.
func (c *Conn) Close() error {
	c.writeMu.Lock()
	c.closed = true
	c.writeMu.Unlock()
	return c.nc.Close()
}

func (c *Conn) writeFrame(opcode byte, data []byte) error {
	c.writeMu.Lock()
	defer c.writeMu.Unlock()
	if c.closed {
		return net.ErrClosed
	}
	return c.writeFrameLocked(opcode, data)
}

func (c *Conn) writeFrameLocked(opcode byte, data []byte) error {
	n := len(data)
	var hdr [10]byte
	hdr[0] = 0x80 | (opcode & 0x0F)
	hdrLen := 2
	switch {
	case n < 126:
		hdr[1] = byte(n)
	case n <= 0xFFFF:
		hdr[1] = 126
		binary.BigEndian.PutUint16(hdr[2:4], uint16(n))
		hdrLen = 4
	default:
		hdr[1] = 127
		binary.BigEndian.PutUint64(hdr[2:10], uint64(n))
		hdrLen = 10
	}
	if _, err := c.nc.Write(hdr[:hdrLen]); err != nil {
		return err
	}
	if n > 0 {
		if _, err := c.nc.Write(data); err != nil {
			return err
		}
	}
	return nil
}
