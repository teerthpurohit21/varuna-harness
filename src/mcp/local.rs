//! A connection between two Varunas of one user: a socket, or a named pipe on Windows.

use std::io::Result;
use std::path::{Path, PathBuf};

use tokio::io::{AsyncRead, AsyncWrite};

#[cfg(unix)]
pub(crate) struct Listener {
    listener: tokio::net::UnixListener,
    /// Only this user may look into it.
    dir: tempfile::TempDir,
}

#[cfg(unix)]
const SOCKET: &str = "tools.sock";

#[cfg(unix)]
impl Listener {
    pub fn open() -> Result<Self> {
        use std::os::unix::fs::PermissionsExt;
        let private = std::fs::Permissions::from_mode(0o700);
        let dir = tempfile::Builder::new().permissions(private).tempdir()?;
        let listener = tokio::net::UnixListener::bind(dir.path().join(SOCKET))?;
        Ok(Self { listener, dir })
    }

    pub fn address(&self) -> PathBuf {
        self.dir.path().join(SOCKET)
    }

    pub async fn accept(&mut self) -> Result<impl AsyncRead + AsyncWrite + use<>> {
        Ok(self.listener.accept().await?.0)
    }
}

#[cfg(unix)]
pub(crate) async fn connect(address: &Path) -> Result<impl AsyncRead + AsyncWrite + use<>> {
    tokio::net::UnixStream::connect(address).await
}

/// By default other users may only read from a pipe, and a connection that says nothing gets no answer.
#[cfg(windows)]
pub(crate) struct Listener {
    /// Waits for the next connection, so there is never a moment without one.
    next: tokio::net::windows::named_pipe::NamedPipeServer,
    address: PathBuf,
}

#[cfg(windows)]
impl Listener {
    pub fn open() -> Result<Self> {
        let address = format!(r"\\.\pipe\varuna-{}", uuid::Uuid::new_v4().simple());
        // `first_pipe_instance`: fail when another program already has the name.
        let next = tokio::net::windows::named_pipe::ServerOptions::new()
            .first_pipe_instance(true)
            .create(&address)?;
        Ok(Self {
            next,
            address: address.into(),
        })
    }

    pub fn address(&self) -> PathBuf {
        self.address.clone()
    }

    pub async fn accept(&mut self) -> Result<impl AsyncRead + AsyncWrite + use<>> {
        self.next.connect().await?;
        let next = tokio::net::windows::named_pipe::ServerOptions::new().create(&self.address)?;
        Ok(std::mem::replace(&mut self.next, next))
    }
}

#[cfg(windows)]
pub(crate) async fn connect(address: &Path) -> Result<impl AsyncRead + AsyncWrite + use<>> {
    use windows_sys::Win32::Foundation::ERROR_PIPE_BUSY;
    const TRIES: u32 = 50;
    const PAUSE: std::time::Duration = std::time::Duration::from_millis(20);
    let options = tokio::net::windows::named_pipe::ClientOptions::new();
    for _ in 0..TRIES {
        match options.open(address) {
            // Two came at once. The next one is being made.
            Err(e) if e.raw_os_error() == Some(ERROR_PIPE_BUSY as i32) => {
                tokio::time::sleep(PAUSE).await;
            }
            done => return done,
        }
    }
    options.open(address)
}

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    #[tokio::test]
    async fn every_program_that_connects_gets_its_own_connection() {
        let mut listener = Listener::open().unwrap();
        let address = listener.address();
        for word in [b"one", b"two"] {
            let (client, server) = tokio::join!(connect(&address), listener.accept());
            let (mut client, mut server) = (Box::pin(client.unwrap()), Box::pin(server.unwrap()));
            client.write_all(word).await.unwrap();
            let mut heard = [0; 3];
            server.read_exact(&mut heard).await.unwrap();
            assert_eq!(&heard, word);
            drop(client);
            assert_eq!(server.read(&mut heard).await.unwrap(), 0, "the end is seen");
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn no_other_user_may_look_into_the_folder_of_the_socket() {
        use std::os::unix::fs::PermissionsExt;
        let listener = Listener::open().unwrap();
        let folder = listener.address().parent().unwrap().metadata().unwrap();
        assert_eq!(folder.permissions().mode() & 0o777, 0o700);
    }
}
