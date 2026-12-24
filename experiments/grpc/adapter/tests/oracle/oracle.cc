// Protobuf C++ (the library that ships with protoc) as an independent answer.
//   oracle SET CASES     one answer line per case line; see README.md for both formats
//   oracle --build SET   does the C++ pool accept the set?
#include <google/protobuf/descriptor.h>
#include <google/protobuf/descriptor.pb.h>
#include <google/protobuf/dynamic_message.h>
#include <google/protobuf/io/coded_stream.h>
#include <google/protobuf/io/zero_copy_stream_impl_lite.h>
#include <google/protobuf/json/json.h>

#include <sys/wait.h>
#include <unistd.h>

#include <fstream>
#include <iostream>
#include <memory>
#include <sstream>
#include <string>

using namespace google::protobuf;

struct Quiet : DescriptorPool::ErrorCollector {
  std::string first;
  void RecordError(absl::string_view file, absl::string_view element, const Message*, ErrorLocation,
                   absl::string_view why) override {
    if (first.empty()) first = std::string(file) + ": " + std::string(element) + ": " + std::string(why);
  }
};

static std::string hex(const std::string& bytes) {
  std::string out;
  for (unsigned char byte : bytes) {
    char text[3];
    snprintf(text, sizeof text, "%02x", byte);
    out += text;
  }
  return out;
}

static std::string unhex(const std::string& text) {
  std::string out;
  for (size_t at = 0; at + 1 < text.size(); at += 2) out += char(std::stoi(text.substr(at, 2), nullptr, 16));
  return out;
}

static std::string line(std::string text) {
  for (char& c : text)
    if (c == '\n' || c == '\t') c = ' ';
  return text;
}

int main(int argc, char** argv) {
  bool build = argc == 3 && std::string(argv[1]) == "--build";
  if (argc != 3) return 2;
  std::ifstream input(argv[build ? 2 : 1], std::ios::binary);
  FileDescriptorSet set;
  if (!set.ParseFromIstream(&input)) return std::cout << "refused\tnot a set\n", 0;
  DescriptorPool pool;
  Quiet errors;
  for (const auto& file : set.file())
    if (!pool.BuildFileCollectingErrors(file, &errors)) {
      std::cout << "refused\t" << line(errors.first) << "\n";
      return build ? 0 : 1;
    }
  if (build) return std::cout << "ok\t\n", 0;

  DynamicMessageFactory factory(&pool);
  // Read first: a child would share the file's position.
  std::stringstream cases;
  cases << std::ifstream(argv[2]).rdbuf();
  for (std::string row; std::getline(cases, row);) {
    if (row.empty() || row[0] == '#') continue;
    std::istringstream columns(row);
    std::string name, way, value;
    std::getline(columns, name, '\t');
    std::getline(columns, way, '\t');
    std::getline(columns, value);
    const Descriptor* type = pool.FindMessageTypeByName(name);
    if (type == nullptr) return std::cerr << "no message " << name << "\n", 1;
    // Protobuf C++ 33.4 ends the process for a nested google.protobuf.Value with nothing set.
    std::cout.flush();
    if (pid_t child = fork()) {
      int status = 0;
      waitpid(child, &status, 0);
      if (!WIFEXITED(status)) std::cout << "aborts\t\n";
      continue;
    }
    std::unique_ptr<Message> message(factory.GetPrototype(type)->New());
    if (way == "json") {
      auto status = json::JsonStringToMessage(value, message.get());
      std::string wire;
      if (!status.ok()) {
        std::cout << "refused\t" << line(std::string(status.message())) << "\n";
      } else if (!message->IsInitialized()) {
        std::cout << "refused\trequired: " << message->InitializationErrorString() << "\n";
      } else {
        {
          io::StringOutputStream stream(&wire);
          io::CodedOutputStream coded(&stream);
          coded.SetSerializationDeterministic(true);
          message->SerializeToCodedStream(&coded);
        }
        std::cout << "ok\t" << hex(wire) << "\n";
      }
    } else {
      std::string text;
      if (!message->ParsePartialFromString(unhex(value))) {
        std::cout << "refused\tdoes not decode" << std::endl;
        _exit(0);
      }
      if (!message->IsInitialized()) {
        std::cout << "refused\trequired: " << message->InitializationErrorString() << std::endl;
        _exit(0);
      }
      auto status = json::MessageToJsonString(*message, &text);
      if (status.ok()) std::cout << "ok\t" << line(text) << "\n";
      else std::cout << "refused\t" << line(std::string(status.message())) << "\n";
    }
    std::cout.flush();
    _exit(0);
  }
}
