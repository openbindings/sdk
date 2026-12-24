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
// speaks just enough HTTP/2 for one client. Its log has call, in (the number of each whole
// message), data (the length and end flag of each DATA frame), rst, goaway and connend
// events. A script may have several parts, split by "|": the first call with this script
// plays the first part, the next call the next one, and all further calls the last. So a
// call that is sent again can be answered differently. The steps of x-script:
//
//	request             wait for the client's END_STREAM
//	recv N              wait for N further messages
//	ping                send a PING and wait for the answer: the client has read what came before
//	gone                wait until the client resets the stream or its connection ends
//	headers K=V ...     response headers; :status and content-type unless given
//	message SEQ         one ordinary Item    zipped SEQ: the same, flagged compressed
//	tiny N              messages 1 to N, each in its own frame
//	short               a message that announces 100 bytes and brings 10
//	junk                a whole message that is not an Item
//	over BYTES          a message prefix announcing this size, and nothing else
//	flood BYTES         messages of 16 KiB past every flow-control window
//	eos                 an empty DATA frame with END_STREAM, so no trailers
//	trailers K=V ...    trailing headers with END_STREAM
//	rst CODE            goaway LAST CODE    sleep MS
//	fin                 end this side of the connection, after everything written before
//	close               close the connection
func serveRaw(listener net.Listener) {
	for {
		conn, err := listener.Accept()
		if err != nil {
			return
		}
		go (&rawConn{conn: conn, pong: make(chan struct{}, 16), streams: map[uint32]*rawStream{}}).serve()
	}
}

// played counts the calls that brought a script.
var played = struct {
	sync.Mutex
	calls map[string]int
}{calls: map[string]int{}}

func part(script string) string {
	played.Lock()
	defer played.Unlock()
	parts := strings.Split(script, "|")
	at := min(played.calls[script], len(parts)-1)
	played.calls[script]++
	return parts[at]
}

// rawStream is what the client did on one stream.
type rawStream struct {
	call     int64
	unread   []byte        // bytes after the last whole message
	arrived  chan struct{} // one entry for each whole message
	ended    chan struct{} // closed at END_STREAM
	gone     chan struct{} // closed at RST_STREAM or the connection's end
	wasReset bool
}

func (s *rawStream) take(data []byte) {
	s.unread = append(s.unread, data...)
	for len(s.unread) >= 5 {
		size := int(binary.BigEndian.Uint32(s.unread[1:]))
		if len(s.unread) < 5+size {
			return
		}
		item := &pb.Item{}
		if err := proto.Unmarshal(s.unread[5:5+size], item); err != nil {
			log.Fatalf("the client's message: %v", err)
		}
		s.unread = s.unread[5+size:]
		line("event=in", kv("id", s.call), kv("seq", item.Seq))
		s.arrived <- struct{}{}
	}
}

// asked marks the peer's own PINGs.
var asked = [8]byte{'t', 'r', 'a', 'f', 'f', 'i', 'c', '?'}

type rawConn struct {
	conn    net.Conn
	mu      sync.Mutex // one writer at a time
	framer  *http2.Framer
	encoded bytes.Buffer
	encoder *hpack.Encoder
	pong    chan struct{}
	streams map[uint32]*rawStream // used by the reading goroutine only
}

func (c *rawConn) serve() {
	defer c.conn.Close()
	defer func() {
		for _, stream := range c.streams {
			if !stream.wasReset {
				close(stream.gone)
			}
		}
	}()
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
			} else if frame.Data == asked {
				c.pong <- struct{}{}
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
			stream := &rawStream{
				call: callIDs.Add(1), arrived: make(chan struct{}, 1024),
				ended: make(chan struct{}), gone: make(chan struct{}),
			}
			c.streams[id] = stream
			line("event=call", kv("id", stream.call), kv("stream", id), kv("method", path), kv("script", script))
			if frame.StreamEnded() {
				close(stream.ended)
			}
			go c.play(id, part(script), stream)
		case *http2.DataFrame:
			line("event=data", kv("stream", frame.StreamID), kv("size", len(frame.Data())), kv("eos", frame.StreamEnded()))
			if n := uint32(len(frame.Data())); n > 0 {
				id := frame.StreamID
				c.write(func() error { return c.framer.WriteWindowUpdate(0, n) })
				c.write(func() error { return c.framer.WriteWindowUpdate(id, n) })
			}
			stream := c.streams[frame.StreamID]
			stream.take(frame.Data())
			if frame.StreamEnded() {
				close(stream.ended)
			}
		case *http2.RSTStreamFrame:
			line("event=rst", kv("stream", frame.StreamID), kv("code", frame.ErrCode))
			if stream := c.streams[frame.StreamID]; stream != nil && !stream.wasReset {
				stream.wasReset = true
				close(stream.gone)
			}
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

func (c *rawConn) play(id uint32, script string, stream *rawStream) {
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
			<-stream.ended
		case "recv":
			for range number(1) {
				<-stream.arrived
			}
		case "ping":
			c.write(func() error { return c.framer.WritePing(false, asked) })
			<-c.pong
			line("event=at", kv("id", stream.call), kv("step", step))
		case "gone":
			<-stream.gone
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
		case "tiny":
			for seq := 1; seq <= number(1); seq++ {
				body, _ := proto.Marshal(&pb.Item{Seq: uint32(seq)})
				if !c.data(id, prefixed(0, len(body), body), false) {
					break
				}
			}
		case "zipped":
			body := item()
			c.data(id, prefixed(1, len(body), body), false)
		case "short":
			c.data(id, prefixed(0, 100, make([]byte, 10)), false)
		case "junk":
			c.data(id, prefixed(0, 2, []byte{0x0a, 0x05}), false)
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
			line("event=at", kv("id", stream.call), kv("step", step))
		case "sleep":
			time.Sleep(time.Duration(number(1)) * time.Millisecond)
		case "fin":
			c.write(c.conn.(*countedConn).Conn.(*net.TCPConn).CloseWrite)
		case "close":
			_ = c.conn.Close()
		default:
			log.Fatalf("unknown raw step %q", step)
		}
	}
	line("event=done", kv("id", stream.call), kv("stream", id))
}
