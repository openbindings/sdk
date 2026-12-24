package main

import (
	"strings"

	"google.golang.org/protobuf/types/descriptorpb"
)

// declared finds what the files of a case declare. protobuf's own registry refuses files that
// are not valid together, which is what some cases are about, so this one judges nothing. Of
// two files that declare one name, the first has it.
type declared struct {
	files      map[string]*descriptorpb.FileDescriptorProto
	symbols    map[string]string // the file that declares a full name
	services   []string
	extensions []extension
	uses       map[string][]string // for each file, the files whose names it uses
}

type extension struct {
	name, of, file string
	number         int32
}

// reference is a type's name as a file has it, with the full name of what it stands in.
type reference struct{ file, scope, name string }

func declare(set *descriptorpb.FileDescriptorSet) *declared {
	d := &declared{
		files:   map[string]*descriptorpb.FileDescriptorProto{},
		symbols: map[string]string{},
		uses:    map[string][]string{},
	}
	var references []reference
	var extensions []extension
	for _, file := range set.File {
		name := file.GetName()
		if _, twice := d.files[name]; twice {
			continue
		}
		d.files[name] = file
		symbol := func(scope, one string) string {
			full := strings.TrimPrefix(scope+"."+one, ".")
			if _, taken := d.symbols[full]; !taken {
				d.symbols[full] = name
			}
			return full
		}
		refer := func(scope, to string) {
			if to != "" {
				references = append(references, reference{name, scope, to})
			}
		}
		fields := func(scope string, all []*descriptorpb.FieldDescriptorProto) {
			for _, field := range all {
				full := symbol(scope, field.GetName())
				refer(scope, field.GetTypeName())
				if field.GetExtendee() != "" {
					refer(scope, field.GetExtendee())
					// The scope stays with it until every name is known.
					extensions = append(extensions, extension{full, scope + " " + field.GetExtendee(), name, field.GetNumber()})
				}
			}
		}
		enums := func(scope string, all []*descriptorpb.EnumDescriptorProto) {
			for _, enum := range all {
				symbol(scope, enum.GetName())
				for _, value := range enum.Value {
					symbol(scope, value.GetName()) // a sibling of its enum
				}
			}
		}
		var messages func(string, []*descriptorpb.DescriptorProto)
		messages = func(scope string, all []*descriptorpb.DescriptorProto) {
			for _, message := range all {
				full := symbol(scope, message.GetName())
				fields(full, message.Field)
				fields(full, message.Extension)
				enums(full, message.EnumType)
				messages(full, message.NestedType)
			}
		}
		scope := file.GetPackage()
		messages(scope, file.MessageType)
		enums(scope, file.EnumType)
		fields(scope, file.Extension)
		for _, service := range file.Service {
			full := symbol(scope, service.GetName())
			d.services = append(d.services, full)
			for _, method := range service.Method {
				symbol(full, method.GetName())
				refer(full, method.GetInputType())
				refer(full, method.GetOutputType())
			}
		}
	}
	for _, one := range references {
		if file, known := d.symbols[d.full(one.scope, one.name)]; known && file != one.file {
			d.uses[one.file] = append(d.uses[one.file], file)
		}
	}
	for _, one := range extensions {
		scope, name, _ := strings.Cut(one.of, " ")
		one.of = d.full(scope, name)
		d.extensions = append(d.extensions, one)
	}
	return d
}

// full is the full name a type's name stands for: as it is after a leading dot, and
// otherwise the innermost one that is declared.
func (d *declared) full(scope, name string) string {
	if strings.HasPrefix(name, ".") {
		return name[1:]
	}
	for ; scope != ""; scope = scope[:max(strings.LastIndex(scope, "."), 0)] {
		if _, known := d.symbols[scope+"."+name]; known {
			return scope + "." + name
		}
	}
	return name
}

// reached gives a file and those it reaches, by an import or by a name it uses.
func (d *declared) reached(name string) (files []*descriptorpb.FileDescriptorProto) {
	seen := map[string]bool{}
	var add func(string)
	add = func(name string) {
		file := d.files[name]
		if seen[name] || file == nil {
			return
		}
		seen[name] = true
		files = append(files, file)
		for _, next := range file.Dependency {
			add(next)
		}
		for _, next := range d.uses[name] {
			add(next)
		}
	}
	add(name)
	return files
}
