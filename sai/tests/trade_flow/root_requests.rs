use super::*;

#[tokio::test]
async fn skip_only_root_get_probes() {
    let p = Profile::new().await;
    for (method, path) in [("GET", "/query"), ("POST", "/")] {
        for line in ["GET /", &format!("{method} {path}")] {
            let mut client = TcpStream::connect(p.listener.local_addr().unwrap())
                .await
                .unwrap();
            client
                .write_all(format!("{line} HTTP/1.1\r\n\r\n").as_bytes())
                .await
                .unwrap();
        }
        assert_eq!(p.request().await.path, path);
    }
}
