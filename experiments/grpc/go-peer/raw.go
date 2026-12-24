package main

import (
	"bytes"
	"encoding/binary"
	"io"
	"log"
	"net"
	"strconv"
	"strings"
	"sync"
	"time"

	"golang.org/x/net/http2"
	"golang.org/x/net/http2/hpack"
	"google.golang.org/protobuf/proto"

	pb "local.test/trafficpeer/trafficpb"
)

// The raw peer writes HTTP/2 frames itself, for answers grpc-go would never give. It
// speaks just enough HTTP/2 for one client. Its log has call, data (the length and
// end flag of each DATA frame), rst, goaway and connend events. Its x-script steps:
//
//	request             wait for the client's END_STREAM
//	headers K=V ...     response headers; :status and content-type unless given
//	message SEQ         one ordinary Item    zipped SEQ: the same, flagged compressed
//	short               a message that announces 100 bytes and brings 10
//	over BYTES          a message prefix announcing this size, and nothing else
//	flood BYTES         messages of 16 KiB past every flow-control window
//	eos                 an empty DATA frame with END_STREAM, so no trailers
//	trailers K=V ...    trailing headers with END_STREAM
//	rst CODE            goaway LAST CODE    sleep MS    close
func serveRaw(listener net.Listener) {
	for {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		go (&rawConn{conn: conn, ended: map[uint32]chan struct{}{}}).serve()
	}
}

type rawConn struct {
	conn    net.Conn
	mu      sync.Mutex // one writer at a time
	framer  *http2.Framer
	encoded bytes.Buffer
	encoder *hpack.Encoder
	ended   map[uint32]chan struct{}
}

func (c *rawConn) serve() {
	defer c.conn.Close()
	preface := make([]byte, len(http2.ClientPreface))
	if _, err := io.ReadFull(c.conn, preface); err != nil || string(preface) != http2.ClientPreface {
		return
	}
	c.framer = http2.NewFramer(c.conn, c.conn)
	c.framer.ReadMetaHeaders = hpack.NewDecoder(4096, nil)
	c.encoder = hpack.NewEncoder(&c.encoded)
	c.write(func() error { return c.framer.WriteSettings() })
	for {
		frame, err := c.framer.ReadFrame()
		if err != nil {
			return
		}
		switch frame := frame.(type) {
		case *http2.SettingsFrame:
			if !frame.IsAck() {
				c.write(c.framer.WriteSettingsAck)
			}
		case *http2.PingFrame:
			if !frame.IsAck() {
				c.write(func() error { return c.framer.WritePing(true, frame.Data) })
			}
		case *http2.MetaHeadersFrame:
			id, script, path := frame.StreamID, "", ""
			for _, field := range frame.Fields {
				switch field.Name {
				case "x-script":
					script = field.Value
				case ":path":
					path = field.Value
				}
			}
			line("event=call", kv("id", callIDs.Add(1)), kv("stream", id), kv("method", path), kv("script", script))
			c.ended[id] = make(chan struct{})
			if frame.StreamEnded() {
				close(c.ended[id])
			}
			go c.play(id, script, c.ended[id])
		case *http2.DataFrame:
			line("event=data", kv("stream", frame.StreamID), kv("size", len(frame.Data())), kv("eos", frame.StreamEnded()))
			if n := uint32(len(frame.Data())); n > 0 {
				id := frame.StreamID
				c.write(func() error { return c.framer.WriteWindowUpdate(0, n) })
				c.write(func() error { return c.framer.WriteWindowUpdate(id, n) })
			}
			if frame.StreamEnded() {
				close(c.ended[frame.StreamID])
			}
		case *http2.RSTStreamFrame:
			line("event=rst", kv("stream", frame.StreamID), kv("code", frame.ErrCode))
		case *http2.GoAwayFrame:
			line("event=goaway", kv("code", frame.ErrCode))
		}
	}
}

func (c *rawConn) write(frame func() error) bool {
	c.mu.Lock()
	defer c.mu.Unlock()
	return frame() == nil
}

func (c *rawConn) headers(id uint32, end bool, fields ...string) bool {
	return c.write(func() error {
		c.encoded.Reset()
		for _, field := range fields {
			at := strings.Index(field[1:], "=") + 1
			_ = c.encoder.WriteField(hpack.HeaderField{Name: field[:at], Value: field[at+1:]})
		}
		return c.framer.WriteHeaders(http2.HeadersFrameParam{
			StreamID: id, BlockFragment: c.encoded.Bytes(), EndStream: end, EndHeaders: true,
		})
	})
}

func (c *rawConn) data(id uint32, bytes []byte, end bool) bool {
	return c.write(func() error { return c.framer.WriteData(id, end, bytes) })
}

func prefixed(flag byte, announced int, body []byte) []byte {
	message := make([]byte, 5, 5+len(body))
	message[0] = flag
	binary.BigEndian.PutUint32(message[1:], uint32(announced))
	return append(message, body...)
}

func (c *rawConn) play(id uint32, script string, ended chan struct{}) {
	for _, step := range strings.Split(script, ";") {
		words := strings.Fields(step)
		if len(words) == 0 {
			continue
		}
		number := func(at int) int {
			n, err := strconv.Atoi(words[at])
			if err != nil {
				log.Fatalf("raw script %q: %v", script, err)
			}
			return n
		}
		item := func() []byte {
			body, err := proto.Marshal(&pb.Item{Seq: uint32(number(1)), Text: "peer"})
			if err != nil {
				log.Fatal(err)
			}
			return body
		}
		switch words[0] {
		case "request":
			<-ended
		case "headers":
			fields := []string{":status=200", "content-type=application/grpc"}
			for _, field := range words[1:] {
				if strings.HasPrefix(field, ":status=") {
					fields[0] = field
				} else if strings.HasPrefix(field, "content-type=") {
					fields[1] = field
				} else {
					fields = append(fields, field)
				}
			}
			c.headers(id, false, fields...)
		case "message":
			body := item()
			c.data(id, prefixed(0, len(body), body), false)
		case "zipped":
			body := item()
			c.data(id, prefixed(1, len(body), body), false)
		case "short":
			c.data(id, prefixed(0, 100, make([]byte, 10)), false)
		case "over":
			c.data(id, prefixed(0, number(1), nil), false)
		case "flood":
			chunk := prefixed(0, 16<<10-5, append([]byte{0x1a, 0xf8, 0x7f}, make([]byte, 16<<10-8)...))
			for left := number(1); left > 0; left -= len(chunk) {
				if !c.data(id, chunk, false) {
					break
				}
			}
			line("event=flooded", kv("wrote", wrote.Load()))
		case "eos":
			c.data(id, nil, true)
		case "trailers":
			c.headers(id, true, words[1:]...)
		case "rst":
			c.write(func() error { return c.framer.WriteRSTStream(id, http2.ErrCode(number(1))) })
		case "goaway":
			c.write(func() error {
				return c.framer.WriteGoAway(uint32(number(1)), http2.ErrCode(number(2)), nil)
			})
		case "sleep":
			time.Sleep(time.Duration(number(1)) * time.Millisecond)
		case "close":
			_ = c.conn.Close()
		default:
			log.Fatalf("unknown raw step %q", step)
		}
	}
	line("event=done", kv("stream", id))
}
