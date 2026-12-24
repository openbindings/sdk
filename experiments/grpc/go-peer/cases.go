package main

import (
	"bufio"
	"bytes"
	"crypto/ecdsa"
	"crypto/elliptic"
	"crypto/rand"
	"crypto/tls"
	"crypto/x509"
	"crypto/x509/pkix"
	"encoding/base64"
	"encoding/binary"
	"encoding/hex"
	"encoding/json"
	"encoding/pem"
	"fmt"
	"io"
	"log"
	"math/big"
	"net"
	"os"
	"strconv"
	"strings"
	"sync"
	"time"

	"golang.org/x/net/http2"
	"golang.org/x/net/http2/hpack"
	reflectionpb "google.golang.org/grpc/reflection/grpc_reflection_v1"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/reflect/protoregistry"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

// The server of the kind's conformance cases (-cases). It does what one case describes and
// writes down what arrived. It judges nothing, but for one question the runner may ask:
// whether two encodings are the same message.
//
// It writes HTTP/2 frames itself, so a step of a case is exactly the frames it names. One
// process serves one case. Both directions are JSON, one object per line.
//
// Stdin: the plan first (see plan), then
//
//	{"server": {...}}      a server step as it stands in the case
//	{"together": true}     keep what follows, and write it at once with the next "received"
//	{"received": true}     answer once the client has read everything sent so far
//	{"again": true}        what follows is for the RPC opened next, or opened since
//	{"same": {"path": P, "a": HEX, "b": HEX}}   two requests of the method with this path
//
// Stdout: ready, then conn, open, message, halfClose, reset, goaway, connEnd, reflection,
// asked, received, same and bye. Stdin's end stops the server.

// plan is the first line of stdin.
type plan struct {
	// Each destination of the case, host:port, gets a listener of its own.
	Destinations []string `json:"destinations"`
	// The names in the certificate; without them, the destination's own host.
	CertificateNames []string `json:"certificateNames"`
	AsksForClient    bool     `json:"asksForClientCertificate"`
	Refuses          bool     `json:"refusesConnections"`
	// The schema: a FileDescriptorSet with its imports, compiled (in Base64) or as the
	// ProtoJSON that a case carries.
	Compiled   string              `json:"compiled"`
	Carried    json.RawMessage     `json:"carried"`
	Reflection map[string]*service `json:"reflection"`
}

// service is what one reflection service declares: the case's own members, with the files
// compiled by the runner in place of their text.
type service struct {
	Compiled     string                     `json:"compiled"` // Base64, with imports
	Status       *int                       `json:"status"`
	HeaderStatus *int                       `json:"headerStatus"`
	HTTP         *int                       `json:"http"`
	Lost         bool                       `json:"lost"`
	Silent       bool                       `json:"silent"`
	Errors       map[string]json.RawMessage `json:"errors"`
	OmitsSent    bool                       `json:"omitsSentFiles"`
	Lists        *bool                      `json:"listsServices"`

	set   *descriptorpb.FileDescriptorSet
	files *protoregistry.Files
}

type command struct {
	Server   json.RawMessage `json:"server"`
	Together bool            `json:"together"`
	Received bool            `json:"received"`
	Again    bool            `json:"again"`
	Same     *struct {
		Path string `json:"path"`
		A    string `json:"a"`
		B    string `json:"b"`
	} `json:"same"`
}

type serverStep struct {
	Message    *string         `json:"message"`
	DetailsHex *string         `json:"detailsHex"`
	Metadata   [][]any         `json:"metadata"`
	Status     json.RawMessage `json:"status"`
	HTTP       *int            `json:"http"`
	Reset      *string         `json:"reset"`
	Lost       bool            `json:"lost"`
	Goaway     *struct {
		Code       string `json:"code"`
		LastStream string `json:"lastStream"`
	} `json:"goaway"`
}

// strict reads JSON and stops the server at a member it does not know.
func strict(text []byte, into any) {
	decoder := json.NewDecoder(bytes.NewReader(text))
	decoder.DisallowUnknownFields()
	if err := decoder.Decode(into); err != nil {
		log.Fatalf("not understood: %v: %s", err, text)
	}
}

var telling sync.Mutex

func tell(event string, fields map[string]any) {
	if fields == nil {
		fields = map[string]any{}
	}
	fields["event"] = event
	text, err := json.Marshal(fields)
	if err != nil {
		log.Fatal(err)
	}
	telling.Lock()
	defer telling.Unlock()
	fmt.Println(string(text))
}

func unbase64(text string) []byte {
	octets, err := base64.StdEncoding.DecodeString(text)
	if err != nil {
		log.Fatal(err)
	}
	return octets
}

func unhex(text string) []byte {
	octets, err := hex.DecodeString(text)
	if err != nil {
		log.Fatal(err)
	}
	return octets
}

func compiled(text string) *descriptorpb.FileDescriptorSet {
	set := &descriptorpb.FileDescriptorSet{}
	if err := proto.Unmarshal(unbase64(text), set); err != nil {
		log.Fatal(err)
	}
	return set
}

type caseServer struct {
	plan   plan
	schema *descriptorpb.FileDescriptorSet
	opened chan *caseStream // the bound RPCs, in order
}

func serveCase() {
	log.SetFlags(0)
	time.AfterFunc(2*time.Minute, func() { log.Fatal("no case takes this long") })
	lines := bufio.NewScanner(os.Stdin)
	lines.Buffer(nil, 64<<20)
	if !lines.Scan() {
		log.Fatal("no plan")
	}
	server := &caseServer{opened: make(chan *caseStream, 64)}
	strict(lines.Bytes(), &server.plan)
	ready := map[string]any{}
	if server.plan.Compiled != "" {
		server.schema = compiled(server.plan.Compiled)
		text, err := protojson.Marshal(server.schema)
		if err != nil {
			log.Fatal(err)
		}
		ready["descriptors"] = json.RawMessage(text)
	}
	for _, service := range server.plan.Reflection {
		if service.Compiled != "" {
			service.set = compiled(service.Compiled)
			files, err := protodesc.NewFiles(service.set)
			if err != nil {
				log.Fatalf("the schema of a reflection service: %v", err)
			}
			service.files = files
		}
	}
	authority := newAuthority()
	ports := map[string]int{}
	for _, destination := range server.plan.Destinations {
		listener, err := net.Listen("tcp4", "127.0.0.1:0")
		if err != nil {
			log.Fatal(err)
		}
		ports[destination] = listener.Addr().(*net.TCPAddr).Port
		if server.plan.Refuses {
			_ = listener.Close()
			continue
		}
		host, _, err := net.SplitHostPort(destination)
		if err != nil {
			log.Fatal(err)
		}
		names := server.plan.CertificateNames
		if names == nil {
			names = []string{host}
		}
		config := &tls.Config{Certificates: []tls.Certificate{authority.leaf(names)}, NextProtos: []string{"h2"}}
		if server.plan.AsksForClient {
			config.ClientAuth = tls.RequestClientCert
		}
		go server.accept(destination, listener, config)
	}
	ready["ports"], ready["ca"] = ports, authority.pem()
	ready["clientChain"], ready["clientKey"] = authority.client()
	tell("ready", ready)

	steps := make(chan command, 256)
	go server.play(steps)
	for lines.Scan() {
		var next command
		strict(lines.Bytes(), &next)
		if same := next.Same; same != nil {
			equal, detail := server.same(same.Path, same.A, same.B)
			tell("same", map[string]any{"same": equal, "detail": detail})
			continue
		}
		steps <- next
	}
	if err := lines.Err(); err != nil {
		log.Fatal(err)
	}
	tell("bye", nil)
}

// peeked gives back the first octet, which tells TLS from plaintext.
type peeked struct {
	net.Conn
	from io.Reader
}

func (c peeked) Read(into []byte) (int, error) { return c.from.Read(into) }

func (s *caseServer) accept(destination string, listener net.Listener, config *tls.Config) {
	for {
		tcp, err := listener.Accept()
		if err != nil {
			return
		}
		go func() {
			defer tcp.Close()
			told := map[string]any{"destination": destination, "tls": false}
			first := make([]byte, 1)
			if _, err := io.ReadFull(tcp, first); err != nil {
				told["failed"] = "it said nothing"
				tell("conn", told)
				return
			}
			var conn net.Conn = peeked{tcp, io.MultiReader(bytes.NewReader(first), tcp)}
			secure := first[0] == 0x16 // a TLS handshake record
			told["tls"] = secure
			if secure {
				secured := tls.Server(conn, config)
				err := secured.Handshake()
				state := secured.ConnectionState()
				told["serverName"], told["clientCertificate"] = state.ServerName, len(state.PeerCertificates) > 0
				if err != nil {
					told["failed"] = err.Error()
					tell("conn", told)
					return
				}
				conn = secured
			}
			tell("conn", told)
			peer := &caseConn{
				server: s, conn: conn, tcp: tcp.(*net.TCPConn), secure: secure, destination: destination,
				acked: make(chan struct{}, 16), over: make(chan struct{}), streams: map[uint32]*caseStream{},
			}
			peer.serve()
			tell("connEnd", map[string]any{"destination": destination})
		}()
	}
}

type caseConn struct {
	server      *caseServer
	conn        net.Conn
	tcp         *net.TCPConn
	secure      bool
	destination string
	mu          sync.Mutex // one writer at a time
	out         *bufio.Writer
	together    bool // nothing is written yet
	framer      *http2.Framer
	encoded     bytes.Buffer
	encoder     *hpack.Encoder
	acked       chan struct{}
	over        chan struct{}
	streams     map[uint32]*caseStream // the reading goroutine's
}

type caseStream struct {
	conn     *caseConn
	id       uint32
	version  string      // of a reflection service, empty for the bound RPC
	begun    bool        // response headers were sent; the answering goroutine's
	unread   []byte      // the reading goroutine's
	requests chan []byte // of a reflection stream
}

func (c *caseConn) write(frame func() error) {
	c.mu.Lock()
	defer c.mu.Unlock()
	_ = frame()
	if !c.together {
		_ = c.out.Flush() // fails only if the client is gone, which the reader reports
	}
}

func (c *caseConn) gather(together bool) {
	c.mu.Lock()
	defer c.mu.Unlock()
	c.together = together
}

func (c *caseConn) serve() {
	defer func() {
		close(c.over)
		for _, stream := range c.streams {
			stream.noMoreRequests()
		}
	}()
	preface := make([]byte, len(http2.ClientPreface))
	if _, err := io.ReadFull(c.conn, preface); err != nil || string(preface) != http2.ClientPreface {
		return
	}
	c.out = bufio.NewWriterSize(c.conn, 1<<16)
	c.framer = http2.NewFramer(c.out, c.conn)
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
				c.acked <- struct{}{}
			}
		case *http2.MetaHeadersFrame:
			c.open(frame)
		case *http2.DataFrame:
			if n := uint32(len(frame.Data())); n > 0 {
				id := frame.StreamID
				c.write(func() error { return c.framer.WriteWindowUpdate(0, n) })
				c.write(func() error { return c.framer.WriteWindowUpdate(id, n) })
			}
			if stream := c.streams[frame.StreamID]; stream != nil {
				stream.take(frame.Data())
				if frame.StreamEnded() {
					stream.halfClose()
				}
			}
		case *http2.RSTStreamFrame:
			if stream := c.streams[frame.StreamID]; stream != nil && stream.version == "" {
				tell("reset", map[string]any{"stream": stream.id, "code": frame.ErrCode.String()})
			}
		case *http2.GoAwayFrame:
			tell("goaway", map[string]any{"code": frame.ErrCode.String()})
		}
	}
}

func (c *caseConn) open(frame *http2.MetaHeadersFrame) {
	if c.streams[frame.StreamID] != nil {
		log.Fatal("a client sent headers twice")
	}
	told := map[string]any{"stream": frame.StreamID, "destination": c.destination, "tls": c.secure}
	metadata := [][2]string{}
	for _, field := range frame.Fields {
		switch field.Name {
		case ":path", ":scheme", ":authority", ":method":
			told[field.Name[1:]] = field.Value
		default:
			metadata = append(metadata, [2]string{field.Name, hex.EncodeToString([]byte(field.Value))})
		}
	}
	told["metadata"] = metadata
	stream := &caseStream{conn: c, id: frame.StreamID}
	c.streams[frame.StreamID] = stream
	const method = "ServerReflection/ServerReflectionInfo"
	switch told["path"] {
	case "/grpc.reflection.v1." + method:
		stream.version = "v1"
	case "/grpc.reflection.v1alpha." + method:
		stream.version = "v1alpha"
	}
	if stream.version == "" {
		tell("open", told)
		c.server.opened <- stream
	} else {
		told["version"] = stream.version
		tell("reflection", told)
		stream.requests = make(chan []byte, 256)
		go stream.reflect(c.server.plan.Reflection[stream.version], stream.requests)
	}
	if frame.StreamEnded() {
		stream.halfClose()
	}
}

func (s *caseStream) noMoreRequests() {
	if s.requests != nil {
		close(s.requests)
		s.requests = nil
	}
}

func (s *caseStream) halfClose() {
	if s.version == "" {
		tell("halfClose", map[string]any{"stream": s.id, "rest": len(s.unread)})
	}
	s.noMoreRequests()
}

func (s *caseStream) take(data []byte) {
	s.unread = append(s.unread, data...)
	for len(s.unread) >= 5 {
		end := 5 + int(binary.BigEndian.Uint32(s.unread[1:]))
		if len(s.unread) < end {
			return
		}
		flag, message := s.unread[0], bytes.Clone(s.unread[5:end])
		s.unread = s.unread[end:]
		if s.version == "" {
			tell("message", map[string]any{"stream": s.id, "flag": flag, "hex": hex.EncodeToString(message)})
		} else if s.requests != nil {
			s.requests <- message
		}
	}
}

func (s *caseStream) headers(end bool, fields ...[2]string) {
	c := s.conn
	c.write(func() error {
		c.encoded.Reset()
		for _, field := range fields {
			_ = c.encoder.WriteField(hpack.HeaderField{Name: field[0], Value: field[1]})
		}
		return c.framer.WriteHeaders(http2.HeadersFrameParam{
			StreamID: s.id, BlockFragment: c.encoded.Bytes(), EndStream: end, EndHeaders: true,
		})
	})
	s.begun = true
}

func (s *caseStream) message(message []byte) {
	if !s.begun {
		s.headers(false, answered(200)...)
	}
	s.conn.write(func() error {
		return s.conn.framer.WriteData(s.id, false, prefixed(0, len(message), message))
	})
}

func answered(status int, more ...[2]string) [][2]string {
	return append([][2]string{{":status", strconv.Itoa(status)}, {"content-type", "application/grpc"}}, more...)
}

// lost closes the connection. What was sent before still arrives: the end follows it.
func (c *caseConn) lost() {
	c.write(c.tcp.CloseWrite)
	select {
	case <-c.over:
	case <-time.After(2 * time.Second):
	}
	_ = c.tcp.Close()
}

// play takes the steps in order. Those for an RPC wait until it is open.
func (s *caseServer) play(steps <-chan command) {
	var stream *caseStream
	for next := range steps {
		if next.Again {
			stream = nil
			continue
		}
		if stream == nil {
			stream = <-s.opened
		}
		if next.Together {
			stream.conn.gather(true)
			continue
		}
		if next.Received {
			c := stream.conn
			c.gather(false)
			c.write(func() error { return c.framer.WritePing(false, asked) })
			select {
			case <-c.acked:
				tell("received", map[string]any{"received": true})
			case <-c.over:
				tell("received", map[string]any{"received": false})
			}
			continue
		}
		var does serverStep
		strict(next.Server, &does)
		stream.do(does)
	}
}

func errorCode(name string) http2.ErrCode {
	for code := range http2.ErrCode(14) {
		if code.String() == name {
			return code
		}
	}
	log.Fatalf("unknown HTTP/2 error code %q", name)
	return 0
}

// pairs reads metadata as the cases write it: text, {hex} for octets that go in Base64, or
// {raw} for the octets of the field value itself.
func pairs(metadata [][]any) [][2]string {
	var all [][2]string
	for _, pair := range metadata {
		if len(pair) != 2 {
			log.Fatalf("a metadata pair not understood: %v", pair)
		}
		value := ""
		switch given := pair[1].(type) {
		case string:
			value = given
		case map[string]any:
			octets, encoded := given["hex"].(string)
			raw, plain := given["raw"].(string)
			if len(given) != 1 || encoded == plain {
				log.Fatalf("a metadata value not understood: %v", given)
			}
			if encoded {
				value = base64.RawStdEncoding.EncodeToString(unhex(octets))
			} else {
				value = string(unhex(raw))
			}
		default:
			log.Fatalf("a metadata value not understood: %v", given)
		}
		all = append(all, [2]string{pair[0].(string), value})
	}
	return all
}

func (s *caseStream) do(does serverStep) {
	c := s.conn
	switch {
	case does.Goaway != nil:
		last := s.id
		switch does.Goaway.LastStream {
		case "this":
		case "before":
			last = 0
			if s.id > 2 {
				last = s.id - 2 // the client's stream before this one
			}
		default:
			log.Fatalf("unknown lastStream %q", does.Goaway.LastStream)
		}
		c.write(func() error { return c.framer.WriteGoAway(last, errorCode(does.Goaway.Code), nil) })
	case does.Reset != nil:
		c.write(func() error { return c.framer.WriteRSTStream(s.id, errorCode(*does.Reset)) })
	case does.Lost:
		c.lost()
	case does.Status != nil:
		status := string(does.Status)
		var text string
		if json.Unmarshal(does.Status, &text) == nil {
			status = text
		}
		end := [][2]string{{"grpc-status", status}}
		if does.Message != nil {
			end = append(end, [2]string{"grpc-message", percent(*does.Message)})
		}
		if does.DetailsHex != nil {
			details := base64.RawStdEncoding.EncodeToString(unhex(*does.DetailsHex))
			end = append(end, [2]string{"grpc-status-details-bin", details})
		}
		end = append(end, pairs(does.Metadata)...)
		if s.begun {
			if does.HTTP != nil {
				log.Fatal("an HTTP status after the response headers")
			}
			s.headers(true, end...)
			return
		}
		http := 200
		if does.HTTP != nil {
			http = *does.HTTP
		}
		s.headers(true, answered(http, end...)...) // trailers only
	case does.HTTP != nil && s.begun: // the end, without a grpc-status
		if *does.HTTP != 200 {
			log.Fatal("another HTTP status after the response headers")
		}
		c.write(func() error { return c.framer.WriteData(s.id, true, nil) })
	case does.HTTP != nil && *does.HTTP == 200:
		s.headers(true, answered(200)...)
	case does.HTTP != nil: // an answer that is not gRPC's, as an intermediary gives
		s.headers(true, [2]string{":status", strconv.Itoa(*does.HTTP)})
	case does.Metadata != nil:
		if s.begun {
			log.Fatal("response headers twice")
		}
		s.headers(false, answered(200, pairs(does.Metadata)...)...)
	case does.Message != nil:
		s.message(unhex(*does.Message))
	default:
		log.Fatal("a server step without a member")
	}
}

// percent writes grpc-message as gRPC does.
func percent(text string) string {
	var all strings.Builder
	for _, octet := range []byte(text) {
		if octet >= 0x20 && octet <= 0x7e && octet != '%' {
			all.WriteByte(octet)
		} else {
			fmt.Fprintf(&all, "%%%02X", octet)
		}
	}
	return all.String()
}

// same reports whether two encodings of a method's request give the same fields with the
// same values.
func (s *caseServer) same(path, a, b string) (bool, string) {
	set := s.schema
	if set == nil && s.plan.Carried != nil {
		set = &descriptorpb.FileDescriptorSet{}
		if err := (protojson.UnmarshalOptions{DiscardUnknown: true}).Unmarshal(s.plan.Carried, set); err != nil {
			return false, fmt.Sprintf("the schema of the case: %v", err)
		}
	}
	for _, version := range []string{"v1", "v1alpha"} {
		if service := s.plan.Reflection[version]; set == nil && service != nil {
			set = service.set
		}
	}
	if set == nil {
		return false, "no schema to compare under"
	}
	files, err := protodesc.FileOptions{AllowUnresolvable: true}.NewFiles(set)
	if err != nil {
		return false, fmt.Sprintf("the schema of the case: %v", err)
	}
	name := protoreflect.FullName(strings.ReplaceAll(strings.TrimPrefix(path, "/"), "/", "."))
	found, err := files.FindDescriptorByName(name)
	if err != nil {
		return false, err.Error()
	}
	method, isMethod := found.(protoreflect.MethodDescriptor)
	if !isMethod {
		return false, path + " is no method"
	}
	read := func(text string) (*dynamicpb.Message, error) {
		message := dynamicpb.NewMessage(method.Input())
		return message, proto.UnmarshalOptions{Resolver: dynamicpb.NewTypes(files)}.Unmarshal(unhex(text), message)
	}
	left, err := read(a)
	if err != nil {
		return false, "the first: " + err.Error()
	}
	right, err := read(b)
	if err != nil {
		return false, "the second: " + err.Error()
	}
	return proto.Equal(left, right), fmt.Sprintf("{%v} and {%v}", left, right)
}

// reflect answers one reflection stream as the case says the service does.
func (s *caseStream) reflect(service *service, requests <-chan []byte) {
	end := func(status int) {
		field := [2]string{"grpc-status", strconv.Itoa(status)}
		if s.begun {
			s.headers(true, field)
		} else {
			s.headers(true, answered(200, field)...)
		}
	}
	switch {
	case service == nil:
		end(12) // the runner sees that a service was asked which the case does not have
		return
	case service.Silent:
		return
	case service.Lost:
		s.conn.lost()
		return
	case service.HTTP != nil:
		s.headers(true, [2]string{":status", strconv.Itoa(*service.HTTP)})
		return
	case service.Status != nil:
		if service.HeaderStatus != nil {
			s.headers(false, answered(200, [2]string{"grpc-status", strconv.Itoa(*service.HeaderStatus)})...)
		}
		end(*service.Status)
		return
	case service.set == nil:
		log.Fatal("a reflection service without an answer")
	}
	sent := map[string]bool{}
	for octets := range requests {
		request := &reflectionpb.ServerReflectionRequest{}
		if err := proto.Unmarshal(octets, request); err != nil {
			log.Fatal(err)
		}
		tell("asked", map[string]any{"version": s.version, "request": request.String()})
		answer, name, file := service.answer(request)
		if wrong, listed := service.Errors[name]; listed {
			var code int32
			var word string
			var ends struct {
				Status *int `json:"status"`
			}
			if json.Unmarshal(wrong, &code) == nil {
				answer = refusal(code)
			} else if json.Unmarshal(wrong, &word) == nil && word == "lost" {
				s.conn.lost()
				return
			} else if strict(wrong, &ends); ends.Status != nil {
				end(*ends.Status)
				return
			} else {
				log.Fatalf("an error not understood: %s", wrong)
			}
		} else if file != nil {
			answer = &reflectionpb.ServerReflectionResponse{MessageResponse: &reflectionpb.ServerReflectionResponse_FileDescriptorResponse{
				FileDescriptorResponse: &reflectionpb.FileDescriptorResponse{FileDescriptorProto: service.with(file, sent)},
			}}
		} else if answer == nil {
			answer = refusal(5) // NOT_FOUND
		}
		answer.ValidHost, answer.OriginalRequest = request.Host, request
		reply, err := proto.Marshal(answer)
		if err != nil {
			log.Fatal(err)
		}
		s.message(reply)
	}
	end(0)
}

func refusal(code int32) *reflectionpb.ServerReflectionResponse {
	return &reflectionpb.ServerReflectionResponse{MessageResponse: &reflectionpb.ServerReflectionResponse_ErrorResponse{
		ErrorResponse: &reflectionpb.ErrorResponse{ErrorCode: code, ErrorMessage: "as the case says"},
	}}
}

// answer finds what a request asks for: an answer that needs no file, or the name that was
// asked for and its file, if there is one.
func (s *service) answer(request *reflectionpb.ServerReflectionRequest) (
	answer *reflectionpb.ServerReflectionResponse, name string, file protoreflect.FileDescriptor,
) {
	switch asks := request.MessageRequest.(type) {
	case *reflectionpb.ServerReflectionRequest_ListServices:
		list := &reflectionpb.ListServiceResponse{}
		if s.Lists == nil || *s.Lists {
			s.files.RangeFiles(func(file protoreflect.FileDescriptor) bool {
				for at := range file.Services().Len() {
					name := string(file.Services().Get(at).FullName())
					list.Service = append(list.Service, &reflectionpb.ServiceResponse{Name: name})
				}
				return true
			})
		}
		answer = &reflectionpb.ServerReflectionResponse{MessageResponse: &reflectionpb.ServerReflectionResponse_ListServicesResponse{ListServicesResponse: list}}
	case *reflectionpb.ServerReflectionRequest_FileByFilename:
		name = asks.FileByFilename
		file, _ = s.files.FindFileByPath(name)
	case *reflectionpb.ServerReflectionRequest_FileContainingSymbol:
		name = asks.FileContainingSymbol
		if found, err := s.files.FindDescriptorByName(protoreflect.FullName(name)); err == nil {
			file = found.ParentFile()
		}
	case *reflectionpb.ServerReflectionRequest_FileContainingExtension:
		wanted := asks.FileContainingExtension
		s.extensions(wanted.ContainingType, func(found protoreflect.ExtensionDescriptor) {
			if int32(found.Number()) == wanted.ExtensionNumber {
				name, file = string(found.FullName()), found.ParentFile()
			}
		})
	case *reflectionpb.ServerReflectionRequest_AllExtensionNumbersOfType:
		numbers := &reflectionpb.ExtensionNumberResponse{BaseTypeName: asks.AllExtensionNumbersOfType}
		s.extensions(numbers.BaseTypeName, func(found protoreflect.ExtensionDescriptor) {
			numbers.ExtensionNumber = append(numbers.ExtensionNumber, int32(found.Number()))
		})
		answer = &reflectionpb.ServerReflectionResponse{MessageResponse: &reflectionpb.ServerReflectionResponse_AllExtensionNumbersResponse{AllExtensionNumbersResponse: numbers}}
	default:
		log.Fatalf("a reflection request not understood: %v", request)
	}
	return answer, name, file
}

// with gives a file and everything it imports, as servers do, but for the files a case
// names under errors and, if it says so, those that were sent before.
func (s *service) with(file protoreflect.FileDescriptor, sent map[string]bool) (files [][]byte) {
	seen := map[string]bool{}
	var add func(string)
	add = func(path string) {
		if seen[path] {
			return
		}
		seen[path] = true
		for _, one := range s.set.File {
			if one.GetName() != path {
				continue
			}
			if _, apart := s.Errors[path]; !apart && !(s.OmitsSent && sent[path]) {
				octets, err := proto.Marshal(one)
				if err != nil {
					log.Fatal(err)
				}
				sent[path] = true
				files = append(files, octets)
			}
			for _, imported := range one.Dependency {
				add(imported)
			}
		}
	}
	add(file.Path())
	return files
}

// extensions visits every extension of a message.
func (s *service) extensions(of string, each func(protoreflect.ExtensionDescriptor)) {
	type holder interface {
		Extensions() protoreflect.ExtensionDescriptors
		Messages() protoreflect.MessageDescriptors
	}
	var walk func(holder)
	walk = func(in holder) {
		for at := range in.Extensions().Len() {
			if one := in.Extensions().Get(at); string(one.ContainingMessage().FullName()) == of {
				each(one)
			}
		}
		for at := range in.Messages().Len() {
			walk(in.Messages().Get(at))
		}
	}
	s.files.RangeFiles(func(file protoreflect.FileDescriptor) bool {
		walk(file)
		return true
	})
}

// issuer signs certificates that exist only as long as this process.
type issuer struct {
	certificate *x509.Certificate
	key         *ecdsa.PrivateKey
}

func newKey() *ecdsa.PrivateKey {
	key, err := ecdsa.GenerateKey(elliptic.P256(), rand.Reader)
	if err != nil {
		log.Fatal(err)
	}
	return key
}

func newAuthority() *issuer {
	made := &issuer{key: newKey()}
	made.certificate = made.sign(&x509.Certificate{
		Subject: pkix.Name{CommonName: "local test authority"}, IsCA: true, BasicConstraintsValid: true,
		KeyUsage: x509.KeyUsageCertSign,
	}, &made.key.PublicKey)
	return made
}

func (i *issuer) sign(wanted *x509.Certificate, key *ecdsa.PublicKey) *x509.Certificate {
	serial, err := rand.Int(rand.Reader, new(big.Int).Lsh(big.NewInt(1), 100))
	if err != nil {
		log.Fatal(err)
	}
	wanted.SerialNumber = serial
	wanted.NotBefore, wanted.NotAfter = time.Now().Add(-time.Hour), time.Now().Add(24*time.Hour)
	parent := i.certificate
	if parent == nil {
		parent = wanted
	}
	octets, err := x509.CreateCertificate(rand.Reader, wanted, parent, key, i.key)
	if err != nil {
		log.Fatal(err)
	}
	made, err := x509.ParseCertificate(octets)
	if err != nil {
		log.Fatal(err)
	}
	return made
}

func (i *issuer) leaf(names []string) tls.Certificate {
	key := newKey()
	wanted := &x509.Certificate{
		Subject: pkix.Name{CommonName: "local test"}, KeyUsage: x509.KeyUsageDigitalSignature,
		ExtKeyUsage: []x509.ExtKeyUsage{x509.ExtKeyUsageServerAuth, x509.ExtKeyUsageClientAuth},
	}
	for _, name := range names {
		if ip := net.ParseIP(name); ip != nil {
			wanted.IPAddresses = append(wanted.IPAddresses, ip)
		} else {
			wanted.DNSNames = append(wanted.DNSNames, name)
		}
	}
	return tls.Certificate{Certificate: [][]byte{i.sign(wanted, &key.PublicKey).Raw}, PrivateKey: key}
}

func (i *issuer) pem() string {
	return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: i.certificate.Raw}))
}

func (i *issuer) client() (chain, key string) {
	leaf := i.leaf([]string{"client.example.com"})
	octets, err := x509.MarshalPKCS8PrivateKey(leaf.PrivateKey)
	if err != nil {
		log.Fatal(err)
	}
	return string(pem.EncodeToMemory(&pem.Block{Type: "CERTIFICATE", Bytes: leaf.Certificate[0]})),
		string(pem.EncodeToMemory(&pem.Block{Type: "PRIVATE KEY", Bytes: octets}))
}
