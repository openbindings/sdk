//! What the names in a parsed `.proto` file mean, by protoc's rules.
//!
//! prost-reflect 0.16.5 looks for names too, and differs: it passes over what is no type where
//! protoc stops at it, and in option values it takes extensions by full name only and wants a
//! colon before every list. So each name is looked up here and handed on in full.
use std::{cell::Cell, collections::HashMap, iter::Peekable};

use prost::Message as _;
use prost_types::{
    DescriptorProto, EnumDescriptorProto, FieldDescriptorProto, FileDescriptorProto,
    UninterpretedOption, field_descriptor_proto::Type,
};

use crate::{
    descriptor::BUNDLED_POOL,
    editions::File,
    editions_text::{Token, Tokens},
    limits::{MAX_NAMES, OVER_NAMES, check_names},
    text_check::Fault,
};

/// The hosts protoc knows for the `[host/type] { … }` form of an `Any`.
const ANY_HOSTS: [&str; 2] = ["type.googleapis.com", "type.googleprod.com"];

/// Implementation bound on the bytes of all names that are tried while looking for what the
/// names in a text mean. A name inside long ones is tried with each of them, and the one found is
/// written out.
const MAX_TRIED: usize = 2 * MAX_NAMES;
const OVER_TRIED: &str = "`.proto` text whose names can mean too much";

/// Writes every name of a type or an extension in full, with a dot before it.
pub(crate) fn resolve(file: &mut FileDescriptorProto) -> Result<(), Fault> {
    let own = file.clone();
    // A field or a method finds a type in what it stands in, so its type's full name is no
    // longer than its own and what the text says. Those in options are counted as they are tried.
    let counted = File::decode(own.encode_to_vec().as_slice());
    if !counted.is_ok_and(|file| check_names(&[file]).is_ok()) {
        return Err(Fault::over(OVER_NAMES));
    }
    let bundled: Vec<_> = BUNDLED_POOL.files().collect();
    let mut names = Names::default();
    names.learn(&own);
    names.delimited = own
        .options
        .as_ref()
        .and_then(|options| delimited(&options.uninterpreted_option));
    // What is imported comes first, for the packages it shares with what is not.
    for imported in [true, false] {
        for file in &bundled {
            if own.dependency.iter().any(|name| name == file.name()) == imported {
                names.hidden = !imported;
                names.learn(file.file_descriptor_proto());
            }
        }
    }
    let done = names.file(file);
    if names.tried.get() > MAX_TRIED {
        return Err(Fault::over(OVER_TRIED));
    }
    done
}

#[derive(Clone, Copy)]
enum Symbol<'a> {
    Package,
    Message(&'a DescriptorProto),
    Enum,
    Extension(&'a FieldDescriptorProto),
    Service,
    /// A field, a oneof, an enum value or a method.
    Member,
}

impl Symbol<'_> {
    fn is_type(self) -> bool {
        matches!(self, Self::Message(_) | Self::Enum)
    }

    /// Whether names can stand after it and a dot.
    fn is_scope(self) -> bool {
        self.is_type() || matches!(self, Self::Package | Self::Service)
    }
}

/// What the file declares, and what the bundled files do, by full name.
#[derive(Default)]
struct Names<'a> {
    known: HashMap<String, Known<'a>>,
    /// Whether what is learned now is of a file that is not imported. No name leads there, but
    /// options do, and fields of what is imported.
    hidden: bool,
    /// What the file says of the encoding of all its messages, if it does.
    delimited: Option<bool>,
    /// The bytes of the names tried so far.
    tried: Cell<usize>,
}

struct Known<'a> {
    symbol: Symbol<'a>,
    hidden: bool,
}

fn join(scope: &str, name: &str) -> String {
    if scope.is_empty() {
        name.to_owned()
    } else {
        format!("{scope}.{name}")
    }
}

impl<'a> Names<'a> {
    fn add(&mut self, scope: &str, name: &str, symbol: Symbol<'a>) {
        let hidden = self.hidden;
        (self.known.entry(join(scope, name))).or_insert(Known { symbol, hidden });
    }

    /// `name` in `scope`, or none once too much was tried. Nothing is found from there on.
    fn joined(&self, scope: &str, name: &str) -> Option<String> {
        let tried = self.tried.get() + scope.len() + 1 + name.len();
        self.tried.set(tried);
        (tried <= MAX_TRIED).then(|| join(scope, name))
    }

    fn get(&self, name: &str) -> Option<Symbol<'a>> {
        let known = self.known.get(name)?;
        (!known.hidden).then_some(known.symbol)
    }

    fn learn(&mut self, file: &'a FileDescriptorProto) {
        let package = file.package();
        for (end, _) in package.match_indices('.').chain([(package.len(), "")]) {
            self.add("", &package[..end], Symbol::Package);
        }
        self.learn_extensions(package, &file.extension);
        for message in &file.message_type {
            self.learn_message(package, message);
        }
        self.learn_enums(package, &file.enum_type);
        for service in &file.service {
            self.add(package, service.name(), Symbol::Service);
            let scope = join(package, service.name());
            for method in &service.method {
                self.add(&scope, method.name(), Symbol::Member);
            }
        }
    }

    fn learn_message(&mut self, scope: &str, message: &'a DescriptorProto) {
        self.add(scope, message.name(), Symbol::Message(message));
        let scope = join(scope, message.name());
        for field in &message.field {
            self.add(&scope, field.name(), Symbol::Member);
        }
        for oneof in &message.oneof_decl {
            self.add(&scope, oneof.name(), Symbol::Member);
        }
        self.learn_extensions(&scope, &message.extension);
        for nested in &message.nested_type {
            self.learn_message(&scope, nested);
        }
        self.learn_enums(&scope, &message.enum_type);
    }

    fn learn_extensions(&mut self, scope: &str, extensions: &'a [FieldDescriptorProto]) {
        for extension in extensions {
            self.add(scope, extension.name(), Symbol::Extension(extension));
        }
    }

    /// An enum's values stand beside it.
    fn learn_enums(&mut self, scope: &str, enums: &'a [EnumDescriptorProto]) {
        for enumeration in enums {
            self.add(scope, enumeration.name(), Symbol::Enum);
            for value in &enumeration.value {
                self.add(scope, value.name(), Symbol::Member);
            }
        }
    }

    /// Looks for `name`, used by what is called `user` in full, from the inside out. The first
    /// scope that has the first part of the name decides. If that is all there is to the name,
    /// `types_only` passes over what is no type.
    fn find(&self, name: &str, user: &str, types_only: bool) -> Option<(String, Symbol<'a>)> {
        if let Some(full) = name.strip_prefix('.') {
            return Some((full.to_owned(), self.get(full)?));
        }
        let (first, rest) = name.split_at(name.find('.').unwrap_or(name.len()));
        let mut scope = user;
        loop {
            scope = scope.rsplit_once('.').map_or("", |(outer, _)| outer);
            let candidate = self.joined(scope, first)?;
            match self.get(&candidate) {
                Some(symbol) if rest.is_empty() && (symbol.is_type() || !types_only) => {
                    return Some((candidate, symbol));
                }
                Some(symbol) if !rest.is_empty() && symbol.is_scope() => {
                    let full = candidate + rest;
                    let symbol = self.get(&full)?;
                    return Some((full, symbol));
                }
                _ if scope.is_empty() => return None,
                _ => {}
            }
        }
    }

    fn write_type(&self, name: &mut Option<String>, user: &str, field: bool) -> Result<(), String> {
        let Some(written) = name.as_deref() else {
            return Ok(());
        };
        match self.find(written, user, field) {
            Some((full, Symbol::Message(_))) => *name = Some(format!(".{full}")),
            Some((full, Symbol::Enum)) if field => *name = Some(format!(".{full}")),
            Some((full, _)) => return Err(format!("{full} is not a message")),
            None => return Err(format!("{written} is declared nowhere in sight")),
        }
        Ok(())
    }

    fn file(&self, file: &mut FileDescriptorProto) -> Result<(), Fault> {
        let package = file.package().to_owned();
        if let Some(options) = &mut file.options {
            // An options statement of the file stands in its package.
            let user = join(&package, "_");
            self.options(
                "FileOptions",
                &mut options.uninterpreted_option,
                &user,
                &[8],
            )?;
        }
        for (index, message) in (0..).zip(&mut file.message_type) {
            self.message(message, &package, &[4, index])?;
        }
        for (index, enumeration) in (0..).zip(&mut file.enum_type) {
            self.enumeration(enumeration, &package, &[5, index])?;
        }
        for (index, service) in (0..).zip(&mut file.service) {
            let user = join(&package, service.name());
            if let Some(options) = &mut service.options {
                let path = [6, index, 3];
                self.options(
                    "ServiceOptions",
                    &mut options.uninterpreted_option,
                    &user,
                    &path,
                )?;
            }
            for (at, method) in (0..).zip(&mut service.method) {
                let (user, path) = (join(&user, method.name()), [6, index, 2, at]);
                for name in [&mut method.input_type, &mut method.output_type] {
                    (self.write_type(name, &user, false)).map_err(|why| Fault::new(&path, why))?;
                }
                if let Some(options) = &mut method.options {
                    let path = [&path[..], &[4]].concat();
                    let options = &mut options.uninterpreted_option;
                    self.options("MethodOptions", options, &user, &path)?;
                }
            }
        }
        for (index, extension) in (0..).zip(&mut file.extension) {
            self.field(extension, &package, &[7, index])?;
        }
        Ok(())
    }

    fn message(
        &self,
        message: &mut DescriptorProto,
        scope: &str,
        path: &[i32],
    ) -> Result<(), Fault> {
        let user = join(scope, message.name());
        let at = |member: i32, index: i32| [path, &[member, index][..]].concat();
        if let Some(options) = &mut message.options {
            let path = [path, &[7]].concat();
            self.options(
                "MessageOptions",
                &mut options.uninterpreted_option,
                &user,
                &path,
            )?;
        }
        for (index, range) in (0..).zip(&mut message.extension_range) {
            if let Some(options) = &mut range.options {
                let options = &mut options.uninterpreted_option;
                let path = [&at(5, index)[..], &[3]].concat();
                self.options("ExtensionRangeOptions", options, &user, &path)?;
            }
        }
        for (index, field) in (0..).zip(&mut message.field) {
            self.field(field, &user, &at(2, index))?;
        }
        for (index, extension) in (0..).zip(&mut message.extension) {
            self.field(extension, &user, &at(6, index))?;
        }
        for (index, oneof) in (0..).zip(&mut message.oneof_decl) {
            let user = join(&user, oneof.name());
            if let Some(options) = &mut oneof.options {
                let options = &mut options.uninterpreted_option;
                let path = [&at(8, index)[..], &[2]].concat();
                self.options("OneofOptions", options, &user, &path)?;
            }
        }
        for (index, nested) in (0..).zip(&mut message.nested_type) {
            self.message(nested, &user, &at(3, index))?;
        }
        for (index, enumeration) in (0..).zip(&mut message.enum_type) {
            self.enumeration(enumeration, &user, &at(4, index))?;
        }
        Ok(())
    }

    fn enumeration(
        &self,
        enumeration: &mut EnumDescriptorProto,
        scope: &str,
        path: &[i32],
    ) -> Result<(), Fault> {
        let user = join(scope, enumeration.name());
        if let Some(options) = &mut enumeration.options {
            let path = [path, &[3]].concat();
            self.options(
                "EnumOptions",
                &mut options.uninterpreted_option,
                &user,
                &path,
            )?;
        }
        for (index, value) in (0..).zip(&mut enumeration.value) {
            let user = join(scope, value.name());
            if let Some(options) = &mut value.options {
                let path = [path, &[2, index, 3]].concat();
                let options = &mut options.uninterpreted_option;
                self.options("EnumValueOptions", options, &user, &path)?;
            }
        }
        Ok(())
    }

    fn field(
        &self,
        field: &mut FieldDescriptorProto,
        scope: &str,
        path: &[i32],
    ) -> Result<(), Fault> {
        let user = join(scope, field.name());
        let fault = |why| Fault::new(path, why);
        self.write_type(&mut field.type_name, &user, true)
            .map_err(fault)?;
        self.write_type(&mut field.extendee, &user, false)
            .map_err(fault)?;
        if let Some(options) = &mut field.options {
            let path = [path, &[8]].concat();
            self.options(
                "FieldOptions",
                &mut options.uninterpreted_option,
                &user,
                &path,
            )?;
        }
        Ok(())
    }

    /// The options at `path`, which are members of `holder`.
    fn options(
        &self,
        holder: &str,
        options: &mut [UninterpretedOption],
        user: &str,
        path: &[i32],
    ) -> Result<(), Fault> {
        for (index, option) in (0..).zip(options) {
            // `uninterpreted_option`, which the parser gives a place.
            let path = &[path, &[999, index]].concat();
            let mut within = format!("google.protobuf.{holder}");
            let mut kind = None;
            for part in &mut option.name {
                let found = if part.is_extension {
                    match self.find(&part.name_part, user, false) {
                        Some((full, Symbol::Extension(extension))) => {
                            part.name_part = format!(".{full}");
                            Some((extension, full))
                        }
                        _ => {
                            let why =
                                format!("option ({}) is declared nowhere in sight", part.name_part);
                            return Err(Fault::new(path, why));
                        }
                    }
                } else {
                    self.member(&within, &part.name_part)
                };
                kind = found.as_ref().and_then(|(field, _)| field.r#type);
                within = found
                    .and_then(|(field, user)| self.message_of(field, &user))
                    .unwrap_or_default();
            }
            // Of a double or a float.
            if let (Some(1 | 2), Some(word)) = (kind, &option.identifier_value) {
                let number = match word.as_str() {
                    "inf" => Some(f64::INFINITY),
                    "nan" => Some(f64::NAN),
                    _ => None,
                };
                if number.is_some() {
                    (option.identifier_value, option.double_value) = (None, number);
                }
            }
            if let Some(value) = &mut option.aggregate_value {
                let mut writer = Aggregate {
                    names: self,
                    tokens: Tokens::new(value).peekable(),
                    out: String::with_capacity(value.len() + value.len() / 8),
                };
                writer
                    .message(&within)
                    .map_err(|why| Fault::new(path, why))?;
                *value = writer.out;
            }
        }
        Ok(())
    }

    fn declaration(&self, message: &str) -> Option<&'a DescriptorProto> {
        match self.known.get(message)?.symbol {
            Symbol::Message(message) => Some(message),
            _ => None,
        }
    }

    fn member(&self, message: &str, name: &str) -> Option<(&'a FieldDescriptorProto, String)> {
        let fields = &self.declaration(message)?.field;
        let found = fields.iter().find(|field| field.name() == name)?;
        Some((found, self.joined(message, name)?))
    }

    /// The full name of the message a field or an extension holds.
    fn message_of(&self, field: &FieldDescriptorProto, user: &str) -> Option<String> {
        let name = field.type_name.as_deref()?;
        match (self.find(name, user, true), name.strip_prefix('.')) {
            (Some((full, _)), _) => Some(full),
            (None, full) => full.map(str::to_owned),
        }
    }
}

/// Whether features among `options` ask for the encoding of a group, or for the other one.
fn delimited(options: &[UninterpretedOption]) -> Option<bool> {
    options.iter().find_map(|option| {
        let mut parts = option.name.iter().map(|part| part.name_part.as_str());
        match (parts.next(), parts.next(), &option.aggregate_value) {
            (Some("features"), Some("message_encoding"), _) => {
                Some(option.identifier_value.as_deref() == Some("DELIMITED"))
            }
            (Some("features"), None, Some(value)) => {
                let mut words = Tokens::new(value).map(|token| token.word);
                words.find(|&word| word == "message_encoding")?;
                Some(words.nth(1) == Some("DELIMITED"))
            }
            _ => None,
        }
    })
}

/// An option value in braces, in protobuf's text format as protox-parse writes it out: tokens
/// with one space between them. It is copied, with names in full and all colons.
struct Aggregate<'n, 'a> {
    names: &'n Names<'a>,
    tokens: Peekable<Tokens<'n>>,
    out: String,
}

impl Aggregate<'_, '_> {
    fn write(&mut self, word: &str) {
        if !self.out.is_empty() {
            self.out.push(' ');
        }
        self.out.push_str(word);
    }

    fn next_is(&mut self, words: &[&str]) -> bool {
        (self.tokens.peek()).is_some_and(|token| words.contains(&token.word))
    }

    /// Copies one token of the writer's, which may be several of the reader's.
    fn copy(&mut self) {
        let Some(Token { word, at }) = self.tokens.next() else {
            return;
        };
        self.write(word);
        let mut end = at + word.len();
        while let Some(Token { word, at }) = self.tokens.next_if(|token| token.at == end) {
            self.out.push_str(word);
            end = at + word.len();
        }
    }

    /// The members of a message called `holder`, or empty where that is not known and the
    /// library will say so. Recursive, within the bound on brackets.
    fn message(&mut self, holder: &str) -> Result<(), String> {
        let mut first = true;
        while self.tokens.peek().is_some() && !self.next_is(&["}", ">"]) {
            if self.next_is(&[",", ";"]) {
                self.copy();
                continue;
            }
            let alone = std::mem::replace(&mut first, false);
            let held = if self.next_is(&["["]) {
                let name = self.bracketed();
                if name.starts_with('.') || name.contains("/.") {
                    return Err(format!("{name} starts with a dot"));
                }
                if let Some((host, name)) = name.split_once('/') {
                    if !ANY_HOSTS.contains(&host) {
                        return Err(format!("{host} is not a host of types"));
                    }
                    if !alone {
                        return Err("an Any holds something else beside its value".into());
                    }
                    let Some((name, Symbol::Message(_))) = self.names.find(name, holder, false)
                    else {
                        return Err(format!("{name} is declared nowhere in sight"));
                    };
                    self.write(&format!("[{host}/{name}]"));
                    Some(name)
                } else {
                    let found = self.names.find(&name, holder, false);
                    let Some((name, Symbol::Extension(extension))) = found else {
                        return Err(format!("extension {name} is declared nowhere in sight"));
                    };
                    self.write(&format!("[{name}]"));
                    self.names.message_of(extension, &name)
                }
            } else {
                self.field(holder)
            };
            let message = (held.as_deref()).and_then(|name| self.names.declaration(name));
            if message.is_some() && self.next_is(&["["]) {
                self.write(":");
            } else if self.next_is(&[":"]) {
                self.copy();
            }
            self.value(&held.unwrap_or_default())?;
        }
        Ok(())
    }

    /// `[`, a name or a host and a name, and `]`, without its brackets.
    fn bracketed(&mut self) -> String {
        self.tokens.next();
        let mut name = String::new();
        while let Some(token) = self.tokens.next_if(|token| token.word != "]") {
            name.push_str(token.word);
        }
        self.tokens.next();
        name
    }

    /// The name of a field. One that is encoded as a group may go by the name of its type,
    /// and the library knows it by no other if the text has the word `group`.
    fn field(&mut self, holder: &str) -> Option<String> {
        let written = self.tokens.next()?.word;
        let own_name = |(field, user): &(&FieldDescriptorProto, String)| {
            let options = field.options.as_ref();
            let own = options.and_then(|options| delimited(&options.uninterpreted_option));
            let group = field.r#type() == Type::Group || own.or(self.names.delimited)?;
            let held = self.names.message_of(field, user).filter(|_| group)?;
            let (beside, name) = (user.rsplit_once('.')?.0, held.rsplit_once('.')?);
            (name.0 == beside).then(|| name.1.to_owned())
        };
        let lower = written.to_ascii_lowercase();
        let found = (self.names.member(holder, written)).or_else(|| {
            (self.names.member(holder, &lower))
                .filter(|found| own_name(found).is_some_and(|name| name == written))
        });
        let Some(found) = found else {
            self.write(written);
            return None;
        };
        match own_name(&found).filter(|_| found.0.r#type() == Type::Group) {
            Some(name) => self.write(&name),
            None => self.write(found.0.name()),
        }
        self.names.message_of(found.0, &found.1)
    }

    /// `held` is the message in it, if it is one.
    fn value(&mut self, held: &str) -> Result<(), String> {
        if self.next_is(&["{", "<"]) {
            self.copy();
            self.message(held)?;
            self.copy();
        } else if self.next_is(&["["]) {
            self.copy();
            while self.tokens.peek().is_some() && !self.next_is(&["]", "}", ">"]) {
                if self.next_is(&[","]) {
                    self.copy();
                } else {
                    self.value(held)?;
                }
            }
            self.copy();
        } else {
            if self.next_is(&["-"]) {
                self.copy();
            }
            let is_string = |token: &Token<'_>| token.word.starts_with(['"', '\'']);
            let string = self.tokens.peek().is_some_and(is_string);
            self.copy();
            while string && self.tokens.peek().is_some_and(is_string) {
                self.copy();
            }
        }
        Ok(())
    }
}
