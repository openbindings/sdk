package main

// The peer's scripts against grpc-go's own client. This checks the peer, not the
// adapter: a script that does not do what it says would make every other test worthless.
// It needs the built peer in TRAFFIC_PEER.

import (
	"bufio"
	"context"
	"fmt"
	"io"
	"os"
	"os/exec"
	"slices"
	"strings"
	"testing"
	"time"

	"google.golang.org/grpc"
	"google.golang.org/grpc/codes"
	"google.golang.org/grpc/credentials/insecure"
	"google.golang.org/grpc/metadata"
	"google.golang.org/grpc/status"

	pb "local.test/trafficpeer/trafficpb"
)

// exchange runs one script against a fresh peer: it sends `inputs` messages, half-closes
// and returns the numbers received, the final status and the peer's own lines.
func exchange(t *testing.T, args []string, method, script string, inputs int) ([]uint32, *status.Status, []string) {
	t.Helper()
	command := exec.Command(os.Getenv("TRAFFIC_PEER"), args...)
	command.Stderr = os.Stderr
	stdin, _ := command.StdinPipe()
	stdout, _ := command.StdoutPipe()
	if err := command.Start(); err != nil {
		t.Fatalf("TRAFFIC_PEER must name the built peer: %v", err)
	}
	scanner := bufio.NewScanner(stdout)
	scanner.Buffer(nil, 1<<20)
	scanner.Scan()
	addr := strings.TrimPrefix(strings.Split(scanner.Text(), "\t")[1], "addr=")
	lines := make(chan []string)
	go func() {
		var all []string
		for scanner.Scan() {
			all = append(all, scanner.Text())
		}
		lines <- all
	}()

	ctx, cancel := context.WithTimeout(context.Background(), 2*time.Second)
	defer cancel()
	conn, err := grpc.NewClient("passthrough:///"+addr, grpc.WithTransportCredentials(insecure.NewCredentials()), grpc.WithDisableRetry())
	if err != nil {
		t.Fatal(err)
	}
	stream, err := conn.NewStream(metadata.AppendToOutgoingContext(ctx, "x-script", script),
		&grpc.StreamDesc{ClientStreams: true, ServerStreams: true}, method)
	var got []uint32
	for seq := 1; err == nil && seq <= inputs; seq++ {
		if stream.SendMsg(&pb.Item{Seq: uint32(seq), Text: "caller"}) != nil {
			break
		}
	}
	if err == nil {
		_ = stream.CloseSend()
	}
	for err == nil {
		item := &pb.Item{}
		if err = stream.RecvMsg(item); err == nil {
			got = append(got, item.Seq)
		}
	}
	if err == io.EOF {
		err = nil
	}
	time.Sleep(50 * time.Millisecond)
	_ = conn.Close()
	_ = stdin.Close()
	seen := <-lines
	if err := command.Wait(); err != nil {
		t.Fatalf("the peer: %v", err)
	}
	return got, status.Convert(err), seen
}

func count(lines []string, event string) (n int) {
	for _, line := range lines {
		if strings.HasPrefix(line, "event="+event+"\t") || line == "event="+event {
			n++
		}
	}
	return n
}

func TestScripts(t *testing.T) {
	const traffic, odd = "/local.traffic.v1.Traffic/", "/local.traffic.v1.Odd/"
	for _, c := range []struct {
		args   []string
		method string
		script string
		inputs int
		got    []uint32
		code   codes.Code
	}{
		{nil, traffic + "One", "recv 1;send 1 0", 1, []uint32{1}, codes.OK},
		{nil, traffic + "Many", "recv all;send 3 10", 1, []uint32{1, 2, 3}, codes.OK},
		{nil, traffic + "Many", "send 2 0;fail 13 late", 1, []uint32{1, 2}, codes.Internal},
		{nil, traffic + "Many", "recv 1;send 1 0;goaway;send 1 0", 1, []uint32{1, 2}, codes.OK},
		{nil, traffic + "Many", "recv 1;send 1 0;sleep 50;cut", 1, []uint32{1}, codes.Unavailable},
		{nil, traffic + "Many", "recv 1;hold", 1, nil, codes.DeadlineExceeded},
		{nil, traffic + "Gather", "recv all;send 1 0", 3, []uint32{1}, codes.OK},
		{nil, traffic + "Talk", "echo", 3, []uint32{1, 2, 3}, codes.OK},
		{nil, traffic + "Talk", "duplex 4 3000", 3, []uint32{1, 2, 3, 4}, codes.OK},
		{nil, odd + "One", "recv 1;send 1 0;fail 13 late", 1, []uint32{1}, codes.Internal},
		{nil, odd + "One", "recv all;send 2 0", 1, []uint32{1, 2}, codes.OK},
		{[]string{"-lie", "drop"}, traffic + "Many", "send 3 0", 1, []uint32{1, 3}, codes.OK},
		{[]string{"-lie", "dup"}, traffic + "Many", "send 3 0", 1, []uint32{1, 2, 2, 3}, codes.OK},
		{[]string{"-lie", "swap"}, traffic + "Many", "send 3 0", 1, []uint32{2, 1, 3}, codes.OK},
		{[]string{"-lie", "ok"}, traffic + "Many", "fail 13 late", 1, nil, codes.OK},
		{[]string{"-lie", "recode"}, traffic + "Many", "fail 13 late", 1, nil, codes.DataLoss},
		{[]string{"-gzip-always"}, traffic + "Many", "send 1 3000", 1, []uint32{1}, codes.OK},
		{[]string{"-age", "300ms", "-grace", "200ms"}, traffic + "Many", "send 1 0;hold", 1, []uint32{1}, codes.Unavailable},
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;trailers grpc-status=0", 1, []uint32{1}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "request;trailers :status=200 content-type=application/grpc grpc-status=14", 1, nil, codes.Unavailable},
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;eos", 1, []uint32{1}, codes.Internal},
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;rst 8", 1, []uint32{1}, codes.Canceled},
		{[]string{"-raw"}, traffic + "Many", "request;goaway 0 0;sleep 50;close", 1, nil, codes.Unavailable},
		{[]string{"-raw"}, traffic + "Many", "request;headers;short;trailers grpc-status=0", 1, nil, codes.Internal},
		{[]string{"-raw"}, traffic + "Many", "request;headers;over 5000000;trailers grpc-status=0", 1, nil, codes.ResourceExhausted},
		{[]string{"-raw"}, traffic + "Many", "request;headers :status=503;eos", 1, nil, codes.Internal},
		// A complete answer stands, whatever follows it.
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;trailers grpc-status=0;fin", 1, []uint32{1}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "recv 2;headers;message 1;trailers grpc-status=5;rst 8", 2, []uint32{1}, codes.NotFound},
		{[]string{"-raw"}, traffic + "Many", "recv 1;goaway 1 0;sleep 50;headers;message 1;trailers grpc-status=0", 1, []uint32{1}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;fin", 1, []uint32{1}, codes.Unavailable},
		{[]string{"-raw"}, traffic + "Many", "request;headers;junk;gone", 1, nil, codes.Internal},
		{[]string{"-raw"}, traffic + "Many", "request;headers;message 1;ping;message 2;trailers grpc-status=0", 1, []uint32{1, 2}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "request;headers;tiny 3;trailers grpc-status=0", 1, []uint32{1, 2, 3}, codes.OK},
		// grpc-go sends a refused call again, also after headers, and the second part answers.
		{[]string{"-raw"}, traffic + "Many", "request;rst 7|request;headers;message 1;trailers grpc-status=0", 1, []uint32{1}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "request;headers;rst 7|request;headers;message 1;trailers grpc-status=0", 1, []uint32{1}, codes.OK},
		{[]string{"-raw"}, traffic + "Many", "request;headers;flood 67108864;trailers grpc-status=0", 1, nil, codes.OK},
	} {
		t.Run(fmt.Sprint(c.args, c.method, c.script), func(t *testing.T) {
			got, ended, lines := exchange(t, c.args, c.method, c.script, c.inputs)
			if strings.Contains(c.script, "flood") {
				t.Logf("%d values, %v, %v", len(got), ended, lines[len(lines)-3:])
				return
			}
			if !slices.Equal(got, c.got) || ended.Code() != c.code {
				t.Errorf("got %v %v, want %v %v\n%s", got, ended, c.got, c.code, strings.Join(lines, "\n"))
			}
			// grpc-go itself sends a call again that the server never processed. So the record shows it when that happens.
			calls := 1
			if strings.Contains(c.script, "goaway 0 0") || strings.Contains(c.script, "rst 7|") {
				calls = 2
			}
			if n := count(lines, "call"); n != calls {
				t.Errorf("%d calls recorded, want %d", n, calls)
			}
			if testing.Verbose() {
				t.Logf("%v\n%s", ended, strings.Join(lines, "\n"))
			}
		})
	}
}
