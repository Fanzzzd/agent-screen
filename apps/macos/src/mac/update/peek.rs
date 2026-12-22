//! One read of the update feed over HTTP, with the user's proxy settings
//! and nothing kept on disk.

use objc2::rc::Retained;
use objc2::runtime::{NSObject, NSObjectProtocol, ProtocolObject};
use objc2::{AnyThread, DefinedClass, define_class, msg_send};
use objc2_foundation::{
    NSData, NSError, NSHTTPURLResponse, NSOperationQueue, NSString, NSURL, NSURLRequest,
    NSURLRequestCachePolicy, NSURLSession, NSURLSessionConfiguration, NSURLSessionDataDelegate,
    NSURLSessionDataTask, NSURLSessionDelegate, NSURLSessionTask, NSURLSessionTaskDelegate,
};
use parking_lot::Mutex;
use std::time::Duration;

/// A feed is about 2 KB.
const MAX_BYTES: usize = 1024 * 1024;

type Done = Box<dyn FnOnce(Option<String>) + Send>;

struct Reading {
    body: Mutex<Vec<u8>>,
    done: Mutex<Option<Done>>,
}

define_class!(
    #[unsafe(super(NSObject))]
    #[thread_kind = AnyThread]
    #[name = "AgentScreenFeedReader"]
    #[ivars = Reading]
    struct Reader;

    unsafe impl NSObjectProtocol for Reader {}

    unsafe impl NSURLSessionDelegate for Reader {}

    unsafe impl NSURLSessionDataDelegate for Reader {
        #[unsafe(method(URLSession:dataTask:didReceiveData:))]
        fn received(&self, _session: &NSURLSession, task: &NSURLSessionDataTask, data: &NSData) {
            let mut body = self.ivars().body.lock();
            if body.len() + data.len() > MAX_BYTES {
                task.cancel();
            } else {
                body.extend_from_slice(&data.to_vec());
            }
        }
    }

    unsafe impl NSURLSessionTaskDelegate for Reader {
        #[unsafe(method(URLSession:task:didCompleteWithError:))]
        fn completed(
            &self,
            _session: &NSURLSession,
            task: &NSURLSessionTask,
            error: Option<&NSError>,
        ) {
            let Some(done) = self.ivars().done.lock().take() else {
                return;
            };
            let status = task
                .response()
                .and_then(|r| r.downcast::<NSHTTPURLResponse>().ok())
                .map(|r| r.statusCode());
            if error.is_some() || status != Some(200) {
                let error = error.map(|e| e.localizedDescription().to_string());
                tracing::info!("update: couldn't read the feed: HTTP {status:?}, {error:?}");
                done(None);
                return;
            }
            let body = std::mem::take(&mut *self.ivars().body.lock());
            done(String::from_utf8(body).ok());
        }
    }
);

/// Read `url` and hand its text to `done` on the main thread: None when it
/// can't be read in `timeout`, or isn't a feed's size.
pub(super) fn fetch(
    url: &str,
    timeout: Duration,
    done: impl FnOnce(Option<String>) + Send + 'static,
) {
    let Some(url) = NSURL::URLWithString(&NSString::from_str(url)) else {
        done(None);
        return;
    };
    let config = NSURLSessionConfiguration::ephemeralSessionConfiguration();
    config.setRequestCachePolicy(NSURLRequestCachePolicy::ReloadIgnoringLocalCacheData);
    config.setTimeoutIntervalForResource(timeout.as_secs_f64());
    let reader = Reader::alloc().set_ivars(Reading {
        body: Mutex::new(Vec::new()),
        done: Mutex::new(Some(Box::new(done))),
    });
    // SAFETY: `Reader` is defined in this file and inherits `NSObject`, whose `-init` takes no arguments.
    let reader: Retained<Reader> = unsafe { msg_send![super(reader), init] };
    // SAFETY: the main queue is a serial queue, as the session asks of its delegate queue. The session retains the
    // delegate until it is invalidated.
    let session = unsafe {
        NSURLSession::sessionWithConfiguration_delegate_delegateQueue(
            &config,
            Some(ProtocolObject::from_ref(&*reader)),
            Some(&NSOperationQueue::mainQueue()),
        )
    };
    session
        .dataTaskWithRequest(&NSURLRequest::requestWithURL(&url))
        .resume();
    session.finishTasksAndInvalidate();
}
