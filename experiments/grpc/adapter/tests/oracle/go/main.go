// Protobuf Go as a second independent answer, with the same arguments as oracle.cc.
package main

import (
	"bufio"
	"encoding/hex"
	"fmt"
	"os"
	"strings"

	"google.golang.org/protobuf/encoding/protojson"
	"google.golang.org/protobuf/proto"
	"google.golang.org/protobuf/reflect/protodesc"
	"google.golang.org/protobuf/reflect/protoreflect"
	"google.golang.org/protobuf/types/descriptorpb"
	"google.golang.org/protobuf/types/dynamicpb"
)

func must(err error) {
	if err != nil {
		fmt.Fprintln(os.Stderr, err)
		os.Exit(1)
	}
}

func refused(err error) {
	text := strings.NewReplacer("\n", " ", "\t", " ", "\u00a0", " ").Replace(err.Error())
	fmt.Printf("refused\t%s\n", text)
}

func main() {
	build := os.Args[1] == "--build"
	path := os.Args[1]
	if build {
		path = os.Args[2]
	}
	bytes, err := os.ReadFile(path)
	must(err)
	set := &descriptorpb.FileDescriptorSet{}
	must(proto.Unmarshal(bytes, set))
	files, err := protodesc.NewFiles(set)
	if build {
		if err != nil {
			refused(err)
		} else {
			fmt.Println("ok\t")
		}
		return
	}
	must(err)
	types := dynamicpb.NewTypes(files)
	cases, err := os.Open(os.Args[2])
	must(err)
	for rows := bufio.NewScanner(cases); rows.Scan(); {
		row := rows.Text()
		if row == "" || row[0] == '#' {
			continue
		}
		column := strings.SplitN(row, "\t", 3)
		found, err := files.FindDescriptorByName(protoreflect.FullName(column[0]))
		must(err)
		message := dynamicpb.NewMessage(found.(protoreflect.MessageDescriptor))
		if column[1] == "json" {
			if err := (protojson.UnmarshalOptions{Resolver: types}).Unmarshal([]byte(column[2]), message); err != nil {
				refused(err)
				continue
			}
			wire, err := proto.MarshalOptions{Deterministic: true}.Marshal(message)
			if err != nil {
				refused(err)
				continue
			}
			fmt.Printf("ok\t%s\n", hex.EncodeToString(wire))
			continue
		}
		wire, err := hex.DecodeString(column[2])
		must(err)
		if err := (proto.UnmarshalOptions{Resolver: types}).Unmarshal(wire, message); err != nil {
			refused(err)
			continue
		}
		text, err := protojson.MarshalOptions{Resolver: types}.Marshal(message)
		if err != nil {
			refused(err)
			continue
		}
		fmt.Printf("ok\t%s\n", text)
	}
}
