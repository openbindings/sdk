//! [`Catalog::reflect`] against a scripted loopback server that records each question.
//! Its services and their files are made here. No method of a service is ever called.
use std::{
    collections::BTreeMap,
    net::SocketAddr,
    pin::Pin,
    sync::{Arc, Mutex},
    time::Duration,
};

use grpc_kind_trial::{Catalog, Code, DialAddress, Grant, Reflected, ResolveError};
use prost::Message as _;
use prost_types::{
    DescriptorProto, FileDescriptorProto, MethodDescriptorProto, ServiceDescriptorProto,
    SourceCodeInfo, source_code_info::Location,
};
use tokio::net::TcpListener;
use tokio_stream::{Stream, StreamExt as _, wrappers::TcpListenerStream};
use tonic::{Request, Response, Status, Streaming, transport::Server};
use tonic_reflection::pb::v1::{
    ErrorResponse, FileDescriptorResponse, ListServiceResponse, ServerReflectionRequest,
    ServerReflectionResponse, ServiceResponse,
    server_reflection_request::MessageRequest,
    server_reflection_response::MessageResponse,
    server_reflection_server::{ServerReflection, ServerReflectionServer},
};

struct Scripted {
    listed: Vec<&'static str>,
    files: BTreeMap<String, FileDescriptorProto>,
    asked: Arc<Mutex<Vec<String>>>,
}

impl Scripted {
    fn answer(&self, asked: &MessageRequest) -> MessageResponse {
        let file = match asked {
            MessageRequest::ListServices(_) => {
                self.log("list");
                let named = |name: &&str| ServiceResponse {
                    name: (*name).to_owned(),
                };
                return MessageResponse::ListServicesResponse(ListServiceResponse {
                    service: self.listed.iter().map(named).collect(),
                });
            }
            MessageRequest::FileContainingSymbol(symbol) => {
                self.log(symbol);
                self.files.values().find(|file| {
                    let names = file.service.iter().map(ServiceDescriptorProto::name);
                    let mut names = names.map(|name| format!("{}.{name}", file.package()));
                    names.any(|name| name == *symbol)
                })
            }
            MessageRequest::FileByFilename(name) => {
                self.log(name);
                self.files.get(name)
            }
            _ => None,
        };
        match file {
            Some(file) => MessageResponse::FileDescriptorResponse(FileDescriptorResponse {
                file_descriptor_proto: vec![file.encode_to_vec()],
            }),
            None => MessageResponse::ErrorResponse(ErrorResponse {
                error_code: Code::NotFound as i32,
                error_message: "not here".into(),
            }),
        }
    }
    fn log(&self, what: &str) {
        self.asked.lock().unwrap().push(what.to_owned());
    }
}

struct Peer(Arc<Scripted>);

#[tonic::async_trait]
impl ServerReflection for Peer {
    type ServerReflectionInfoStream =
        Pin<Box<dyn Stream<Item = Result<ServerReflectionResponse, Status>> + Send>>;

    async fn server_reflection_info(
        &self,
        request: Request<Streaming<ServerReflectionRequest>>,
    ) -> Result<Response<Self::ServerReflectionInfoStream>, Status> {
        let server = self.0.clone();
        let answers = request.into_inner().map(move |asked| {
            let asked = asked?.message_request.expect("a question");
            Ok(ServerReflectionResponse {
                message_response: Some(server.answer(&asked)),
                ..Default::default()
            })
        });
        Ok(Response::new(Box::pin(answers)))
    }
}

/// A file with one message and services of one method each.
fn file(name: &str, imports: &[&str], message: &str, services: &[&str]) -> FileDescriptorProto {
    let service = |name: &&str| ServiceDescriptorProto {
        name: Some((*name).to_owned()),
        method: vec![MethodDescriptorProto {
            name: Some("Do".into()),
            input_type: Some(".t.Shared".into()),
            output_type: Some(".t.Shared".into()),
            ..Default::default()
        }],
        ..Default::default()
    };
    FileDescriptorProto {
        name: Some(name.to_owned()),
        syntax: Some("proto3".into()),
        package: Some("t".into()),
        dependency: imports.iter().map(ToString::to_string).collect(),
        message_type: vec![DescriptorProto {
            name: Some(message.to_owned()),
            ..Default::default()
        }],
        service: services.iter().map(service).collect(),
        ..Default::default()
    }
}

/// The server's address and what it is asked.
async fn serve(listed: &[&'static str]) -> (SocketAddr, Arc<Mutex<Vec<String>>>) {
    let mut files = [
        file("shared.proto", &[], "Shared", &[]),
        file("one.proto", &["shared.proto"], "One", &["First", "Second"]),
        file("two.proto", &["shared.proto"], "Two", &["Third"]),
    ];
    // The service's place, and one place without a comment.
    files[1].source_code_info = Some(SourceCodeInfo {
        location: [Some("What it does.\n".to_owned()), None]
            .map(|leading_comments| Location {
                path: vec![6, 0],
                span: vec![3, 0, 5, 1],
                leading_comments,
                ..Location::default()
            })
            .into(),
    });
    let asked = Arc::new(Mutex::new(Vec::new()));
    let scripted = Arc::new(Scripted {
        listed: listed.to_vec(),
        files: files.map(|f| (f.name().to_owned(), f)).into(),
        asked: asked.clone(),
    });
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let address = listener.local_addr().expect("address");
    let server = Server::builder().add_service(ServerReflectionServer::new(Peer(scripted)));
    tokio::spawn(server.serve_with_incoming(TcpListenerStream::new(listener)));
    (address, asked)
}

async fn reflect(address: SocketAddr, consent: bool) -> Result<Reflected, ResolveError> {
    let location = DialAddress::parse(&format!("grpc://{address}")).expect("an address");
    let mut grant = Grant::new(address, Duration::from_secs(5)).expect("a grant");
    if consent {
        grant = grant.authorize_reflection();
    }
    Catalog::reflect(&location, &grant).await
}

fn selectors(reflected: &Reflected) -> Vec<String> {
    let methods = reflected.catalog.methods().into_iter();
    methods.map(|method| method.selector).collect()
}

#[tokio::test]
async fn every_listed_service_is_loaded_and_each_file_is_asked_for_once() {
    let (address, asked) = serve(&["t.Third", "t.First", "t.Second", "t.First"]).await;
    let reflected = reflect(address, true).await.expect("the listing");
    assert_eq!(
        selectors(&reflected),
        ["t.First/Do", "t.Second/Do", "t.Third/Do"]
    );
    assert_eq!(reflected.undescribed, Vec::<String>::new());
    assert_eq!(
        *asked.lock().unwrap(),
        ["list", "t.First", "t.Third", "shared.proto"]
    );
}

/// A source pull describes operations with them, so they are kept here and only here.
#[tokio::test]
async fn the_comments_of_a_listed_service_are_kept() {
    let (address, _) = serve(&["t.First"]).await;
    let listed = reflect(address, true).await.expect("a catalog");
    let method = listed.catalog.descriptor("t.First/Do").expect("a method");
    let file = method.parent_service().parent_file();
    let places = file.file_descriptor_proto().source_code_info.as_ref();
    let places = &places.expect("the places").location;
    assert_eq!(places.len(), 1, "{places:?}");
    assert_eq!(places[0].leading_comments(), "What it does.\n");
}

#[tokio::test]
async fn a_service_that_the_server_lists_and_does_not_describe_is_named() {
    let (address, _) = serve(&["t.Ghost", "t.Third"]).await;
    let reflected = reflect(address, true).await.expect("the listing");
    assert_eq!(selectors(&reflected), ["t.Third/Do"]);
    assert_eq!(reflected.described, ["t.Third"]);
    assert_eq!(reflected.undescribed, ["t.Ghost"]);
}

/// A file can declare a service that this server does not serve.
#[tokio::test]
async fn a_service_that_the_server_does_not_list_is_told_apart() {
    let (address, _) = serve(&["t.First"]).await;
    let reflected = reflect(address, true).await.expect("the listing");
    assert_eq!(selectors(&reflected), ["t.First/Do", "t.Second/Do"]);
    assert_eq!(reflected.described, ["t.First"]);
}

#[tokio::test]
async fn a_server_without_services_gives_an_empty_catalog() {
    let (address, _) = serve(&[]).await;
    let reflected = reflect(address, true).await.expect("the listing");
    assert_eq!(selectors(&reflected), Vec::<String>::new());
}

#[tokio::test]
async fn without_consent_nothing_is_asked() {
    let (address, asked) = serve(&["t.Third"]).await;
    let refused = reflect(address, false).await.expect_err("no consent");
    assert!(
        matches!(refused, ResolveError::ReflectionNotAuthorized(_)),
        "{refused:?}"
    );
    assert!(asked.lock().unwrap().is_empty());
}
