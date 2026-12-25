// Command trafficpeer is an independent gRPC peer for the adapter's tests: grpc-go
// answers every call, and this file only decides what the handlers do and writes down
// what they saw. It listens on 127.0.0.1 alone.
//
// Stdout carries one event per line, as tab-separated key=value fields:
//
//	ready     addr, go, grpc, descriptors (the FileDescriptorSet as ProtoJSON)
//	conn      a connection was accepted
//	connend   error, errno: reading from it ended, with the system's number or 0
//	call      id, method, authority, keys, trial, bin, script, left_ms
//	in, out   id, n, seq, size, text: one message received, or handed to grpc-go
//	eof       id, n: the client's half-close was read
//	at        id, step: a step that waits has begun
//	done      id, code, ctx, in, out, disorder, step: how the handler saw the call end
//	end       id, code: how grpc-go's own stats hook saw it end
//	progress  answers the progress command: sent, received, wrote, read, wrote_app
//
// Stdin takes "open NAME" (release a gate) and "progress". Its end stops the server.
//
// A call's x-script metadata is a list of steps separated by ";":
//
//	headers            send response headers now
//	recv N | recv all  read N messages, or to the half-close
//	send N SIZE        send N messages with a pad of SIZE bytes; seq counts from 1
//	echo               send back every message until the half-close
//	duplex N SIZE      send while another goroutine reads to the half-close
//	sleep MS           hold (until the call's context ends)   gate NAME
//	gzip               ask grpc-go to compress what follows
//	cut                reset the TCP connection   fin: close it   goaway: GracefulStop
//	fail CODE TEXT     end with this status, two typed details and trailers
//
// Without a fail step the call ends OK. -lie makes the peer misbehave on purpose, to
// show that the tests notice.
package main

import (
	"bufio"
	"context"
	"encoding/base64"
	"errors"
	"flag"
	"fmt"
	"io"
	"log"
	"maps"
	"net"
	"os"
	"runtime"
	"runtime/debug"
	"slices"
	"strconv"
	"strings"
	"sync"
	"sync/atomic"
	"syscall"
	"time"

	"google.golang.org/genproto/googleapis/rpc/errdetails"
	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/encoding"
	"google.golang.org/grpc/encoding/gzip"
	"google.golang.org/grpc/keepalive"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/peer"
	"google.golang.org/grpc/reflection"
	v1alphagrpc "google.golang.org/grpc/reflection/grpc_reflection_v1alpha"
	"google.golang.org/grpc/stats"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/types/descriptorpb"

	pb "local.test/trafficpeer/trafficpb"
)

// lifetime is a backstop only; the end of stdin is the ordinary shutdown.
const lifetime = 120 * time.Second

// listed bounds how many messages of a call are written one by one.
const listed = 64

var (
	lie       = flag.String("lie", "", "drop, dup, swap, ok, recode or mute: misbehave on purpose")
	reflected = flag.String("reflection", "", "v1, v1alpha, both or none")
	gzipped   = flag.Bool("gzip-always", false, "compress every response, whatever the client accepts")
	age       = flag.Duration("age", 0, "MaxConnectionAge: GOAWAY after this time")
	grace     = flag.Duration("grace", 0, "MaxConnectionAgeGrace: close this long after the GOAWAY")
	certs     = flag.String("tls", "", "a folder with server.pem and server-key.pem: serve TLS")
	cases     = flag.Bool("cases", false, "serve one conformance case, told on stdin (cases.go)")
	raw       = flag.Bool("raw", false, "answer with hand-written HTTP/2 frames instead of grpc-go")

	out   sync.Mutex
	gates sync.Map // name -> chan struct{}

	sent, received, wroteApp, wrote, read, callIDs atomic.Int64
)

func line(fields ...string) {
	out.Lock()
	defer out.Unlock()
	fmt.Println(strings.Join(fields, "\t"))
}

func kv(key string, value any) string {
	text := fmt.Sprint(value)
	return key + "=" + strings.NewReplacer("\t", " ", "\n", " ").Replace(text)
}

func main() {
	flag.Parse()
	if *cases {
		serveCase()
		return
	}
	log.SetFlags(0)
	time.AfterFunc(lifetime, func() { log.Fatalf("still running after %v", lifetime) })
	listener, err := net.Listen("tcp4", "127.0.0.1:0")
	if err != nil {
		log.Fatal(err)
	}
	counted := &countedListener{Listener: listener}
	if *raw {
		ready(listener)
		go serveRaw(counted)
		commands(nil)
		line("event=bye")
		return
	}

	options := []grpc.ServerOption{
		grpc.StatsHandler(hook{}),
		grpc.WaitForHandlers(true),
		grpc.MaxRecvMsgSize(64 << 20),
		grpc.MaxSendMsgSize(64 << 20),
		grpc.KeepaliveParams(keepalive.ServerParameters{MaxConnectionAge: *age, MaxConnectionAgeGrace: *grace}),
	}
	if *gzipped {
		// The older option: grpc-go then compresses without looking at what the
		// client said it accepts. Real servers are still configured this way.
		options = append(options, grpc.RPCCompressor(grpc.NewGZIPCompressor()))
	}
	if *certs != "" {
		identity, err := credentials.NewServerTLSFromFile(*certs+"/server.pem", *certs+"/server-key.pem")
		if err != nil {
			log.Fatal(err)
		}
		options = append(options, grpc.Creds(identity))
	}
	server := grpc.NewServer(options...)
	traffic := &traffic{server: server}
	pb.RegisterTrafficServer(server, traffic)
	server.RegisterService(&oddService, traffic)
	if *reflected == "v1" || *reflected == "both" {
		reflection.RegisterV1(server)
	}
	if *reflected == "v1alpha" || *reflected == "both" {
		v1alphagrpc.RegisterServerReflectionServer(server,
			reflection.NewServer(reflection.ServerOptions{Services: server}))
	}
	ready(listener)
	served := make(chan error, 1)
	go func() { served <- server.Serve(counted) }()
	commands(server)
	server.Stop()
	if err := <-served; err != nil && !errors.Is(err, grpc.ErrServerStopped) {
		log.Fatal(err)
	}
	line("event=bye")
}

func ready(listener net.Listener) {
	set := &descriptorpb.FileDescriptorSet{
		File: []*descriptorpb.FileDescriptorProto{protodesc.ToFileDescriptorProto(pb.File_traffic_proto)},
	}
	text, err := protojson.Marshal(set)
	if err != nil {
		log.Fatal(err)
	}
	line("event=ready", kv("addr", listener.Addr()), kv("go", runtime.Version()),
		kv("grpc", grpcVersion()), kv("descriptors", string(text)))
}

func commands(_ *grpc.Server) {
	scanner := bufio.NewScanner(os.Stdin)
	for scanner.Scan() {
		fields := strings.Fields(scanner.Text())
		switch {
		case len(fields) == 2 && fields[0] == "open":
			close(gate(fields[1]))
		case len(fields) == 1 && fields[0] == "progress":
			line("event=progress", kv("sent", sent.Load()), kv("received", received.Load()),
				kv("wrote", wrote.Load()), kv("read", read.Load()), kv("wrote_app", wroteApp.Load()))
		default:
			log.Fatalf("unknown command %q", scanner.Text())
		}
	}
}

func gate(name string) chan struct{} {
	entry, _ := gates.LoadOrStore(name, make(chan struct{}))
	return entry.(chan struct{})
}

// grpcVersion is the grpc-go version linked into this binary, not the one requested.
func grpcVersion() string {
	if info, ok := debug.ReadBuildInfo(); ok {
		for _, dep := range info.Deps {
			if dep.Path == "google.golang.org/grpc" && dep.Replace == nil {
				return dep.Version
			}
		}
	}
	return "unknown"
}

// ---------------------------------------------------------------------------
// The handlers

type traffic struct {
	pb.UnimplementedTrafficServer
	server *grpc.Server
}

func (t *traffic) One(ctx context.Context, request *pb.Item) (*pb.Item, error) {
	single := &single{ctx: ctx, request: request}
	if err := t.play(single); err != nil {
		return nil, err
	}
	return single.response, nil
}

func (t *traffic) Many(request *pb.Item, stream grpc.ServerStreamingServer[pb.Item]) error {
	return t.play(&once{ServerStream: stream, request: request})
}

func (t *traffic) Gather(stream grpc.ClientStreamingServer[pb.Item, pb.Item]) error {
	return t.play(stream)
}

func (t *traffic) Talk(stream grpc.BidiStreamingServer[pb.Item, pb.Item]) error {
	return t.play(stream)
}

// oddService serves methods declared with one response through grpc-go's stream
// handler, which does not count the responses.
var oddService = grpc.ServiceDesc{
	ServiceName: "local.traffic.v1.Odd",
	HandlerType: (*any)(nil),
	Streams: []grpc.StreamDesc{
		{StreamName: "One", Handler: odd, ServerStreams: true, ClientStreams: true},
		{StreamName: "Gather", Handler: odd, ServerStreams: true, ClientStreams: true},
	},
	Metadata: "traffic.proto",
}

func odd(service any, stream grpc.ServerStream) error { return service.(*traffic).play(stream) }

// wire is what a script needs of a call.
type wire interface {
	Context() context.Context
	RecvMsg(any) error
	SendMsg(any) error
	SendHeader(metadata.MD) error
	SetTrailer(metadata.MD)
}

// single is a unary call: one request, one response.
type single struct {
	ctx      context.Context
	request  *pb.Item
	response *pb.Item
}

func (s *single) Context() context.Context        { return s.ctx }
func (s *single) SendHeader(md metadata.MD) error { return grpc.SendHeader(s.ctx, md) }
func (s *single) SetTrailer(md metadata.MD)       { _ = grpc.SetTrailer(s.ctx, md) }
func (s *single) RecvMsg(m any) error {
	if s.request == nil {
		return io.EOF
	}
	proto.Merge(m.(proto.Message), s.request)
	s.request = nil
	return nil
}
func (s *single) SendMsg(m any) error {
	s.response = m.(*pb.Item)
	return nil
}

// once is a server-streaming call, whose request grpc-go has already read.
type once struct {
	grpc.ServerStream
	request *pb.Item
}

func (o *once) RecvMsg(m any) error {
	if o.request == nil {
		return io.EOF
	}
	proto.Merge(m.(proto.Message), o.request)
	o.request = nil
	return nil
}

type callKey struct{}

// call is one RPC as its handler saw it.
type call struct {
	wire
	id       string
	in, out  int64
	seq      uint32
	disorder int
	held     *pb.Item
	mu       sync.Mutex
}

func (t *traffic) play(w wire) error {
	incoming, _ := metadata.FromIncomingContext(w.Context())
	script := strings.Join(incoming.Get("x-script"), ";")
	id, _ := w.Context().Value(callKey{}).(string)
	c := &call{wire: w, id: id}
	step, err := c.run(t, script)
	ctx := "live"
	if cause := w.Context().Err(); cause != nil {
		ctx = cause.Error()
	}
	if *lie == "ok" {
		err = nil
	}
	if *lie == "recode" && err != nil {
		err = status.Error(codes.DataLoss, "recoded")
	}
	line("event=done", "id="+id, kv("code", status.Code(err)), kv("ctx", ctx), kv("in", c.in),
		kv("out", c.out), kv("disorder", c.disorder), kv("step", step))
	return err
}

// run returns the step at which the call ended, and its status.
func (c *call) run(t *traffic, script string) (string, error) {
	for _, step := range strings.Split(script, ";") {
		words := strings.Fields(step)
		if len(words) == 0 {
			continue
		}
		if err := c.step(t, words); err != nil {
			return step, err
		}
	}
	return "end", nil
}

func (c *call) step(t *traffic, words []string) error {
	number := func(at int) int {
		if at >= len(words) {
			return 0
		}
		n, err := strconv.Atoi(words[at])
		if err != nil {
			log.Fatalf("script %q: %v", words, err)
		}
		return n
	}
	ctx := c.Context()
	switch words[0] {
	case "headers":
		return c.SendHeader(metadata.Pairs("x-peer", "hello"))
	case "recv":
		if words[1] == "all" {
			return c.drain()
		}
		for range number(1) {
			if _, err := c.receive(); err != nil {
				return err
			}
		}
	case "send":
		c.at(words)
		return c.sendMany(number(1), number(2))
	case "echo":
		for {
			item, err := c.receive()
			if err == io.EOF {
				return nil
			}
			if err != nil {
				return err
			}
			if err := c.send(item); err != nil {
				return err
			}
		}
	case "duplex":
		reading := make(chan error, 1)
		go func() { reading <- c.drain() }()
		if err := c.sendMany(number(1), number(2)); err != nil {
			return err
		}
		return <-reading
	case "sleep":
		select {
		case <-time.After(time.Duration(number(1)) * time.Millisecond):
		case <-ctx.Done():
			return status.FromContextError(ctx.Err()).Err()
		}
	case "hold":
		c.at(words)
		<-ctx.Done()
		return status.FromContextError(ctx.Err()).Err()
	case "gate":
		c.at(words)
		select {
		case <-gate(words[1]):
		case <-ctx.Done():
			return status.FromContextError(ctx.Err()).Err()
		}
	case "gzip":
		err := grpc.SetSendCompressor(ctx, gzip.Name)
		line("event=gzip", "id="+c.id, kv("error", err), kv("known", encoding.GetCompressor(gzip.Name) != nil))
	case "cut", "fin":
		from, _ := peer.FromContext(ctx)
		conn, ok := conns.Load(from.Addr.String())
		if !ok {
			log.Fatalf("no connection from %v", from.Addr)
		}
		tcp := conn.(*countedConn).Conn.(*net.TCPConn)
		if words[0] == "cut" {
			_ = tcp.SetLinger(0)
		}
		_ = tcp.Close()
	case "goaway":
		go t.server.GracefulStop()
		// GracefulStop has no signal for "GOAWAY written"; the client's own view of it
		// is asserted by what still arrives afterwards.
		time.Sleep(100 * time.Millisecond)
	case "fail":
		code := codes.Code(number(1))
		c.SetTrailer(metadata.Pairs("x-trailer", "after"))
		failure, err := status.New(code, strings.Join(words[2:], " ")).WithDetails(
			&errdetails.ErrorInfo{Reason: "SCRIPTED", Domain: "local.test"},
			&errdetails.RetryInfo{})
		if err != nil {
			log.Fatal(err)
		}
		return failure.Err()
	default:
		log.Fatalf("unknown step %q", words)
	}
	return nil
}

func (c *call) at(words []string) {
	line("event=at", "id="+c.id, kv("step", strings.Join(words, " ")))
}

func (c *call) drain() error {
	for {
		if _, err := c.receive(); err == io.EOF {
			return nil
		} else if err != nil {
			return err
		}
	}
}

func (c *call) receive() (*pb.Item, error) {
	item := &pb.Item{}
	if err := c.RecvMsg(item); err != nil {
		if err == io.EOF {
			line("event=eof", "id="+c.id, kv("n", c.in))
		}
		return nil, err
	}
	c.in++
	received.Add(1)
	if int64(item.Seq) != c.in {
		c.disorder++
	}
	c.list("in", c.in, item)
	return item, nil
}

func (c *call) sendMany(count, size int) error {
	for range count {
		c.seq++
		if err := c.send(&pb.Item{Seq: c.seq, Text: "peer", Pad: make([]byte, size)}); err != nil {
			return err
		}
	}
	return nil
}

func (c *call) send(item *pb.Item) error {
	c.out++
	write := func(items ...*pb.Item) error {
		for _, item := range items {
			if err := c.SendMsg(item); err != nil {
				return err
			}
		}
		return nil
	}
	var err error
	switch {
	case *lie == "drop" && c.out == 2: // recorded as sent, and not sent
	case *lie == "dup" && c.out == 2:
		err = write(item, item)
	case *lie == "swap" && c.out == 1:
		c.held = item
	case *lie == "swap" && c.out == 2:
		err = write(item, c.held)
	default:
		err = write(item)
	}
	if err != nil {
		c.out--
		return err
	}
	sent.Add(1)
	wroteApp.Add(int64(proto.Size(item)))
	c.list("out", c.out, item)
	return nil
}

func (c *call) list(event string, n int64, item *pb.Item) {
	if n <= listed && *lie != "mute" {
		line("event="+event, "id="+c.id, kv("n", n), kv("seq", item.Seq), kv("size", len(item.Pad)), kv("text", item.Text))
	}
}

// ---------------------------------------------------------------------------
// What reached the socket and grpc-go, whatever the handlers do

type hook struct{}

func (hook) TagRPC(ctx context.Context, _ *stats.RPCTagInfo) context.Context {
	return context.WithValue(ctx, callKey{}, fmt.Sprint(callIDs.Add(1)))
}

func (hook) HandleRPC(ctx context.Context, event stats.RPCStats) {
	id, _ := ctx.Value(callKey{}).(string)
	switch event := event.(type) {
	case *stats.InHeader:
		left := "none"
		if deadline, ok := ctx.Deadline(); ok {
			left = fmt.Sprint(time.Until(deadline).Milliseconds())
		}
		get := func(key string) string { return strings.Join(event.Header.Get(key), ",") }
		line("event=call", "id="+id, "method="+event.FullMethod, kv("authority", get(":authority")),
			kv("keys", strings.Join(slices.Sorted(maps.Keys(event.Header)), ",")),
			kv("trial", get("x-trial")), kv("bin", base64.StdEncoding.EncodeToString([]byte(get("x-trial-bin")))),
			kv("script", get("x-script")), kv("left_ms", left))
	case *stats.End:
		line("event=end", "id="+id, kv("code", status.Code(event.Error)))
	}
}

func (hook) TagConn(ctx context.Context, _ *stats.ConnTagInfo) context.Context { return ctx }
func (hook) HandleConn(context.Context, stats.ConnStats)                       {}

var conns sync.Map // remote address -> *countedConn

type countedListener struct{ net.Listener }

func (l *countedListener) Accept() (net.Conn, error) {
	conn, err := l.Listener.Accept()
	if err != nil {
		return nil, err
	}
	counted := &countedConn{Conn: conn}
	conns.Store(conn.RemoteAddr().String(), counted)
	line("event=conn")
	return counted, nil
}

// errno is the system's number for why reading from a connection ended, and 0 for a plain end.
func errno(err error) int {
	var number syscall.Errno
	if errors.As(err, &number) {
		return int(number)
	}
	return 0
}

type countedConn struct {
	net.Conn
	ended sync.Once
}

func (c *countedConn) Read(p []byte) (int, error) {
	n, err := c.Conn.Read(p)
	read.Add(int64(n))
	if err != nil {
		c.ended.Do(func() { line("event=connend", kv("error", err), kv("errno", errno(err))) })
	}
	return n, err
}

func (c *countedConn) Write(p []byte) (int, error) {
	n, err := c.Conn.Write(p)
	wrote.Add(int64(n))
	return n, err
}
