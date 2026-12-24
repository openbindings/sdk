package main

// The case server against grpc-go's own client. Like peer_test.go, this checks the server
// and not the adapter.

import (
	"bufio"
	"context"
	"crypto/tls"
	"crypto/x509"
	"encoding/base64"
	"encoding/json"
	"fmt"
	"io"
	"net"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials"
	"google.golang.org/grpc/metadata"
	reflectionpb "google.golang.org/grpc/reflection/grpc_reflection_v1"
	"google.golang.org/grpc/status"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/types/descriptorpb"

	pb "local.test/trafficpeer/trafficpb"
)

const (
	away = "api.example.com:443"
	many = "/local.traffic.v1.Traffic/Many"
)

type running struct {
	t      *testing.T
	stdin  io.WriteCloser
	events chan map[string]any
	conn   *grpc.ClientConn
}

// begin starts the server for one case and connects to it by the name the case would use.
func begin(t *testing.T, reflection string) *running {
	t.Helper()
	set := &descriptorpb.FileDescriptorSet{File: []*descriptorpb.FileDescriptorProto{
		protodesc.ToFileDescriptorProto(pb.File_traffic_proto),
	}}
	octets, err := proto.Marshal(set)
	if err != nil {
		t.Fatal(err)
	}
	schema := base64.StdEncoding.EncodeToString(octets)
	command := exec.Command(os.Getenv("TRAFFIC_PEER"), "-cases")
	command.Stderr = os.Stderr
	stdin, _ := command.StdinPipe()
	stdout, _ := command.StdoutPipe()
	if err := command.Start(); err != nil {
		t.Fatalf("TRAFFIC_PEER must name the built peer: %v", err)
	}
	one := &running{t: t, stdin: stdin, events: make(chan map[string]any, 100)}
	go func() {
		scanner := bufio.NewScanner(stdout)
		scanner.Buffer(nil, 1<<20)
		for scanner.Scan() {
			var event map[string]any
			_ = json.Unmarshal(scanner.Bytes(), &event)
			one.events <- event
		}
		close(one.events)
	}()
	one.say(fmt.Sprintf(`{"destinations":[%q],"compiled":%q,"reflection":{%s}}`,
		away, schema, strings.ReplaceAll(reflection, "SCHEMA", schema)))
	ready := one.event("ready")
	port := ready["ports"].(map[string]any)[away].(float64)
	roots := x509.NewCertPool()
	roots.AppendCertsFromPEM([]byte(ready["ca"].(string)))
	one.conn, err = grpc.NewClient("passthrough:///"+away,
		grpc.WithTransportCredentials(credentials.NewTLS(&tls.Config{RootCAs: roots})),
		grpc.WithContextDialer(func(ctx context.Context, _ string) (net.Conn, error) {
			return (&net.Dialer{}).DialContext(ctx, "tcp4", fmt.Sprintf("127.0.0.1:%d", int(port)))
		}))
	if err != nil {
		t.Fatal(err)
	}
	t.Cleanup(func() {
		_ = one.conn.Close()
		_ = stdin.Close()
		for range one.events {
		}
		if err := command.Wait(); err != nil {
			t.Errorf("the server: %v", err)
		}
	})
	return one
}

func (r *running) say(line string) { _, _ = fmt.Fprintln(r.stdin, line) }

func (r *running) event(name string) map[string]any {
	r.t.Helper()
	for {
		select {
		case event, more := <-r.events:
			if !more {
				r.t.Fatalf("the server ended without %s", name)
			}
			if event["event"] == name {
				return event
			}
		case <-time.After(5 * time.Second):
			r.t.Fatalf("no %s", name)
		}
	}
}

func TestCaseSteps(t *testing.T) {
	answer := fmt.Sprintf(`{"message":"%x"}`, []byte{8, 7}) // seq: 7
	for _, c := range []struct {
		name  string
		steps []string
		got   []uint32
		code  codes.Code
	}{
		{"one value", []string{answer, `{"status":0}`}, []uint32{7}, codes.OK},
		{"trailers only", []string{`{"status":9,"message":"caf\u00e9 100%"}`}, nil, codes.FailedPrecondition},
		{"HTTP status beside a gRPC one", []string{`{"http":503,"status":7}`}, nil, codes.PermissionDenied},
		{"HTTP status in headers of their own", []string{
			`{"http":503,"metadata":[["x-a","b"]]}`, `{"status":7}`,
		}, nil, codes.PermissionDenied},
		// grpc-go gives up on such an answer, and names the content type it got.
		{"another content type", []string{
			`{"metadata":[["content-type","text/html"]]}`, `{"status":7}`,
		}, nil, codes.Unknown},
		{"HTTP status alone", []string{`{"http":404}`}, nil, codes.Unimplemented},
		{"no status", []string{answer, `{"http":200}`}, []uint32{7}, codes.Internal},
		{"reset", []string{answer, `{"reset":"INTERNAL_ERROR"}`}, []uint32{7}, codes.Internal},
		{"lost", []string{answer, `{"lost":true}`}, []uint32{7}, codes.Unavailable},
		{"goaway for later streams", []string{
			`{"goaway":{"lastStream":"this","code":"NO_ERROR"}}`, answer, `{"status":0}`,
		}, []uint32{7}, codes.OK},
		{"at once", []string{"together", answer, answer, `{"status":0}`, "received"}, []uint32{7, 7}, codes.OK},
		// grpc-go opens such an RPC a second time by itself.
		{"refused", []string{`{"reset":"REFUSED_STREAM"}`, "again", answer, `{"status":0}`}, []uint32{7}, codes.OK},
		{"goaway for this stream", []string{
			`{"goaway":{"lastStream":"before","code":"NO_ERROR"}}`, "again", answer, `{"status":0}`,
		}, []uint32{7}, codes.OK},
	} {
		t.Run(c.name, func(t *testing.T) {
			server := begin(t, "")
			for _, step := range c.steps {
				if !strings.HasPrefix(step, "{") {
					server.say(`{"` + step + `":true}`)
				} else {
					server.say(`{"server":` + step + `}`)
				}
			}
			ctx, cancel := context.WithTimeout(context.Background(), 5*time.Second)
			defer cancel()
			ctx = metadata.AppendToOutgoingContext(ctx, "x-tag", "a")
			stream, err := server.conn.NewStream(ctx, &grpc.StreamDesc{ServerStreams: true}, many)
			if err == nil {
				err = stream.SendMsg(&pb.Item{Seq: 5})
			}
			if err == nil || err == io.EOF {
				err = stream.CloseSend()
			}
			var got []uint32
			for err == nil {
				item := &pb.Item{}
				if err = stream.RecvMsg(item); err == nil {
					got = append(got, item.Seq)
				}
			}
			if err == io.EOF {
				err = nil
			}
			if !slices.Equal(got, c.got) || status.Code(err) != c.code {
				t.Errorf("%v %v, expected %v %v", got, err, c.got, c.code)
			}
			if c.name == "trailers only" && status.Convert(err).Message() != "caf\u00e9 100%" {
				t.Errorf("message %q", status.Convert(err).Message())
			}
			conn := server.event("conn")
			if conn["tls"] != true || conn["serverName"] != "api.example.com" {
				t.Errorf("connection %v", conn)
			}
			open := server.event("open")
			if open["path"] != many || open["scheme"] != "https" || open["authority"] != away ||
				!strings.Contains(fmt.Sprint(open["metadata"]), "[x-tag 61]") {
				t.Errorf("open %v", open)
			}
			if message := server.event("message"); message["hex"] != "0805" {
				t.Errorf("message %v", message)
			}
			server.event("halfClose")
			if c.name == "another content type" && !strings.Contains(status.Convert(err).Message(), `"text/html"`) {
				t.Errorf("message %q", status.Convert(err).Message())
			}
			if c.name == "reset" {
				if own := server.event("resets"); own["code"] != "INTERNAL_ERROR" {
					t.Errorf("its own reset %v", own)
				}
			}
			if c.name == "at once" {
				if read := server.event("received"); read["received"] != true {
					t.Errorf("read %v", read)
				}
			}
		})
	}
}

func TestCaseMessages(t *testing.T) {
	server := begin(t, "")
	for _, c := range []struct {
		a, b string
		same bool
	}{
		{"08051201" + "61", "1201" + "61" + "0805", true}, // the order of fields
		{"0805", "0806", false},
		{"0805", "", false},
		{"", "0800", true}, // a default written out
		{"0805", "ff", false},
	} {
		server.say(fmt.Sprintf(`{"same":{"path":%q,"a":%q,"b":%q}}`, many, c.a, c.b))
		if answer := server.event("same"); answer["same"] != c.same {
			t.Errorf("%v: %v", c, answer)
		}
	}
}

func TestCaseReflection(t *testing.T) {
	const symbol = "local.traffic.v1.Traffic"
	// protobuf's own registry refuses both files: a name without its leading dot whose file
	// is not imported, and a name declared twice.
	const given = `"given":[
		{"name":"t.proto","package":"local.traffic.v1","service":[{"name":"Traffic","method":[
			{"name":"U","inputType":"a.A","outputType":".local.traffic.a.A"}]}]},
		{"name":"a.proto","package":"local.traffic.a","messageType":[{"name":"A"},{"name":"A"}]},
		{"name":"b.proto","package":"b","messageType":[{"name":"A"}]}]`
	for _, c := range []struct {
		name, service string
		want          string
	}{
		{"file", `"v1":{"compiled":"SCHEMA"}`, "1 files"},
		{"given files", `"v1":{` + strings.Join(strings.Fields(given), "") + `}`, "2 files"},
		{"only the file asked for", `"v1":{"sendsOnlyAsked":true,` + strings.Join(strings.Fields(given), "") + `}`, "1 files"},
		{"error", `"v1":{"compiled":"SCHEMA","errors":{"` + symbol + `":13}}`, "error 13"},
		{"ends", `"v1":{"compiled":"SCHEMA","errors":{"` + symbol + `":{"status":5}}}`, "NotFound"},
		{"breaks", `"v1":{"compiled":"SCHEMA","errors":{"` + symbol + `":"lost"}}`, "Unavailable"},
		{"status", `"v1":{"status":16}`, "Unauthenticated"},
		{"header status", `"v1":{"status":16,"headerStatus":12}`, "Unauthenticated"},
		{"no service", ``, "Unimplemented"},
		{"silent", `"v1":{"silent":true}`, "DeadlineExceeded"},
	} {
		t.Run(c.name, func(t *testing.T) {
			server := begin(t, c.service)
			ctx, cancel := context.WithTimeout(context.Background(), time.Second)
			defer cancel()
			stream, err := reflectionpb.NewServerReflectionClient(server.conn).ServerReflectionInfo(ctx)
			if err != nil {
				t.Fatal(err)
			}
			_ = stream.Send(&reflectionpb.ServerReflectionRequest{
				MessageRequest: &reflectionpb.ServerReflectionRequest_FileContainingSymbol{FileContainingSymbol: symbol},
			})
			answer, err := stream.Recv()
			got := status.Code(err).String()
			if err == nil {
				got = fmt.Sprintf("%d files", len(answer.GetFileDescriptorResponse().GetFileDescriptorProto()))
				if wrong := answer.GetErrorResponse(); wrong != nil {
					got = fmt.Sprintf("error %d", wrong.ErrorCode)
				}
			}
			if got != c.want {
				t.Errorf("%s (%v), expected %s", got, err, c.want)
			}
			if asked := server.event("reflection"); asked["version"] != "v1" {
				t.Errorf("%v", asked)
			}
		})
	}
}
