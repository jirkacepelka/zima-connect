//! Answers to what other devices ask for.

use super::*;

impl Node {
    /// Pass a question to the app and wait for its answer (`sms_reply` and the like).
    async fn ask_app(
        &self,
        seconds: u64,
        no_answer: &str,
        question: impl FnOnce(u64) -> Event,
    ) -> Response {
        let next = &self.inner.next_call;
        let req_id = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let (tx, rx) = tokio::sync::oneshot::channel();
        self.inner.rpc.lock().unwrap().insert(req_id, tx);
        let _ = self.inner.events.send(question(req_id));
        let Ok(Ok(value)) = tokio::time::timeout(Duration::from_secs(seconds), rx).await else {
            self.inner.rpc.lock().unwrap().remove(&req_id);
            return Response::refuse(Code::NoAnswer, no_answer);
        };
        match value.get("error").and_then(|e| e.as_str()) {
            Some(m) => Response::refuse(Code::Other, m),
            None => Response::Json { value },
        }
    }

    pub(crate) async fn handle_device_request<R: tokio::io::AsyncRead + Unpin>(
        &self,
        req: &Request,
        recv: &mut R,
        remote: &str,
    ) -> Result<Response> {
        let cap = match req {
            Request::Clipboard { .. } => Some(Cap::Clipboard),
            Request::Ring | Request::RingStop => Some(Cap::Ring),
            Request::Notify { .. } => Some(Cap::Notifications),
            Request::File { .. } => Some(Cap::Files),
            Request::OpenUrl { .. } => Some(Cap::Clipboard),
            Request::Sms { .. } | Request::SmsPush { .. } => Some(Cap::Sms),
            Request::Phone { .. } | Request::PhonePush { .. } => Some(Cap::Calls),
            Request::Battery { .. } => Some(Cap::Status),
            Request::Remote { .. } => Some(Cap::Remote),
            Request::Screen { .. } => Some(Cap::Screen),
            Request::Files { .. } => Some(Cap::Storage),
            _ => None, // Ping
        };
        let who = match self.authorize(remote, cap).await {
            Ok(w) => w,
            Err(refused) => return Ok(refused.into()),
        };
        let ev = &self.inner.events;
        Ok(match req {
            Request::Ping => Response::Ok,
            Request::Clipboard { text } => {
                let _ = ev.send(Event::Clipboard {
                    from: who.id,
                    from_name: who.name,
                    text: text.clone(),
                });
                Response::Ok
            }
            Request::RingStop => {
                let _ = ev.send(Event::RingStop {
                    from: who.id,
                    from_name: who.name,
                });
                Response::Ok
            }
            Request::Ring => {
                let _ = ev.send(Event::Ring {
                    from: who.id,
                    from_name: who.name,
                });
                Response::Ok
            }
            Request::OpenUrl { url } => {
                if url.starts_with("http://") || url.starts_with("https://") {
                    let _ = ev.send(Event::OpenUrl {
                        from: who.id,
                        from_name: who.name,
                        url: url.clone(),
                    });
                    Response::Ok
                } else {
                    Response::refuse(Code::Other, "only web links can be opened")
                }
            }
            Request::SmsPush {
                address,
                name,
                body,
            } => {
                let _ = ev.send(Event::SmsReceived {
                    from: who.id,
                    from_name: who.name,
                    address: address.clone(),
                    name: name.clone(),
                    body: body.clone(),
                });
                Response::Ok
            }
            Request::PhonePush {
                state,
                number,
                name,
            } => {
                let _ = ev.send(Event::PhoneState {
                    from: who.id,
                    from_name: who.name,
                    state: state.clone(),
                    number: number.clone(),
                    name: name.clone(),
                });
                Response::Ok
            }
            Request::Files { op } => {
                let op = op.clone();
                self.ask_app(
                    20,
                    "the device did not answer (is file sharing on?)",
                    |req_id| Event::FilesRequest {
                        req_id,
                        from: who.id,
                        from_name: who.name,
                        op,
                    },
                )
                .await
            }
            Request::Screen { op } => {
                let op = op.clone();
                self.ask_app(
                    10,
                    "the phone did not answer (is screen sharing on?)",
                    |req_id| Event::ScreenRequest {
                        req_id,
                        from: who.id,
                        from_name: who.name,
                        op,
                    },
                )
                .await
            }
            Request::Phone { op } => {
                let op = op.clone();
                self.ask_app(
                    15,
                    "the phone did not answer (are phone calls shared on it?)",
                    |req_id| Event::PhoneRequest {
                        req_id,
                        from: who.id,
                        from_name: who.name,
                        op,
                    },
                )
                .await
            }
            Request::Sms { op } => {
                let op = op.clone();
                self.ask_app(
                    20,
                    "the phone did not answer (are text messages shared on it?)",
                    |req_id| Event::SmsRequest {
                        req_id,
                        from: who.id,
                        from_name: who.name,
                        op,
                    },
                )
                .await
            }
            Request::Battery { percent, charging } => {
                let _ = ev.send(Event::Battery {
                    from: who.id,
                    from_name: who.name,
                    percent: (*percent).min(100),
                    charging: *charging,
                });
                Response::Ok
            }
            Request::Remote { input } => {
                let _ = ev.send(Event::Remote {
                    from: who.id,
                    from_name: who.name,
                    input: input.clone(),
                });
                Response::Ok
            }
            Request::Notify { app, title, body } => {
                let _ = ev.send(Event::Notification {
                    from: who.id,
                    from_name: who.name,
                    app: app.clone(),
                    title: title.clone(),
                    body: body.clone(),
                });
                Response::Ok
            }
            Request::File { name, size } => {
                let max = 20u64 * 1024 * 1024 * 1024;
                if *size > max {
                    return Ok(Response::refuse(Code::Full, "file too large"));
                }
                match self.receive_file(name, *size, recv).await {
                    Ok(path) => {
                        let _ = ev.send(Event::FileReceived {
                            from: who.id,
                            from_name: who.name,
                            name: name.clone(),
                            path: path.to_string_lossy().into_owned(),
                            size: *size,
                        });
                        Response::Ok
                    }
                    Err(e) => Response::failed(e),
                }
            }
            _ => Response::refuse(Code::UnknownRequest, "unexpected request"),
        })
    }

    async fn receive_file<R: tokio::io::AsyncRead + Unpin>(
        &self,
        name: &str,
        size: u64,
        recv: &mut R,
    ) -> Result<PathBuf> {
        let mut file = Receiving::begin(&self.inner.cfg.download_dir, name, size).await?;
        file.fill(recv, size).await?;
        file.finish().await
    }
}
