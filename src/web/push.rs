use super::{Rejected, lan::Pairing, random_token, reject};
use axum::http::{StatusCode, Uri};
use base64::{Engine, engine::general_purpose::URL_SAFE_NO_PAD};
use sad_web_push::{
    ContentEncoding, HyperWebPushClient, SubscriptionInfo, Urgency, VapidSignatureBuilder,
    WebPushClient, WebPushError, WebPushMessage, WebPushMessageBuilder,
};
use serde_json::json;
use std::{
    hash::{BuildHasher, RandomState},
    io,
    path::Path,
    sync::{Arc, Mutex},
    time::Duration,
};

#[derive(Clone)]
pub(super) struct Device(pub String);

struct Registration {
    device: String,
    id: String,
    subscription: SubscriptionInfo,
}

pub(super) struct Push {
    pairing: Arc<Mutex<Pairing>>,
    registration: Mutex<Option<Registration>>,
    client: HyperWebPushClient,
    key: Vec<u8>,
    links: RandomState,
    pub(super) public_key: String,
}

impl Push {
    pub(super) fn new(pairing: Arc<Mutex<Pairing>>, links: RandomState) -> io::Result<Self> {
        let key = rcgen::KeyPair::generate_for(&rcgen::PKCS_ECDSA_P256_SHA256)
            .map_err(io::Error::other)?
            .serialize_der();
        let public_key = VapidSignatureBuilder::from_der_no_sub(key.as_slice())
            .map_err(io::Error::other)?
            .get_public_key();
        Ok(Self {
            pairing,
            registration: Mutex::default(),
            client: HyperWebPushClient::with_timeout(Duration::from_secs(5))
                .map_err(io::Error::other)?,
            key,
            links,
            public_key: URL_SAFE_NO_PAD.encode(public_key),
        })
    }

    pub(super) fn session_link(&self, file: &Path) -> String {
        format!("{:016x}", self.links.hash_one(file))
    }

    pub(super) fn recipient(&self, device: &Device) -> Option<String> {
        if !self.pairing.lock().unwrap().authorized(&device.0) {
            return None;
        }
        self.registration
            .lock()
            .unwrap()
            .as_ref()
            .filter(|row| row.device == device.0)
            .map(|row| row.id.clone())
    }

    pub(super) fn update(
        &self,
        device: Device,
        subscription: Option<SubscriptionInfo>,
    ) -> Result<(), Rejected> {
        if let Some(sub) = &subscription {
            if !allowed_endpoint(&sub.endpoint) {
                return Err(reject(
                    StatusCode::BAD_REQUEST,
                    "不支持这个浏览器的推送服务。",
                ));
            }
            self.message(sub, "/")
                .map_err(|_| reject(StatusCode::BAD_REQUEST, "推送订阅无效。"))?;
        }
        let pairing = self.pairing.lock().unwrap();
        if !pairing.authorized(&device.0) {
            return Err(reject(StatusCode::UNAUTHORIZED, "请重新配对。"));
        }
        let mut slot = self.registration.lock().unwrap();
        *slot = match subscription {
            Some(subscription) => Some(Registration {
                device: device.0,
                subscription,
                id: random_token()
                    .map_err(|_| reject(StatusCode::INTERNAL_SERVER_ERROR, "无法保存推送订阅。"))?,
            }),
            None => None,
        };
        Ok(())
    }

    pub(super) async fn send(&self, id: &str, path: &str) -> Result<(), Rejected> {
        let subscription = {
            let pairing = self.pairing.lock().unwrap();
            let slot = self.registration.lock().unwrap();
            slot.as_ref()
                .filter(|row| row.id == id && pairing.authorized(&row.device))
                .map(|row| row.subscription.clone())
                .ok_or_else(no_subscription)?
        };
        let result = match self.message(&subscription, path) {
            Ok(message) => self.client.send(message).await,
            Err(error) => Err(error),
        };
        match result {
            Ok(()) => Ok(()),
            Err(WebPushError::EndpointNotFound(_) | WebPushError::EndpointNotValid(_)) => {
                let mut slot = self.registration.lock().unwrap();
                if slot.as_ref().is_some_and(|row| row.id == id) {
                    *slot = None;
                }
                Err(no_subscription())
            }
            Err(_) => Err(reject(
                StatusCode::BAD_GATEWAY,
                "推送服务未接受通知，请检查电脑网络后重试。",
            )),
        }
    }

    fn message(
        &self,
        subscription: &SubscriptionInfo,
        path: &str,
    ) -> Result<WebPushMessage, WebPushError> {
        let signature =
            VapidSignatureBuilder::from_der(self.key.as_slice(), subscription)?.build()?;
        let payload = json!({"path": path}).to_string();
        let mut message = WebPushMessageBuilder::new(subscription);
        message.set_vapid_signature(signature);
        message.set_ttl(600);
        message.set_urgency(Urgency::High);
        message.set_payload(ContentEncoding::Aes128Gcm, payload.as_bytes());
        message.build()
    }
}

fn no_subscription() -> Rejected {
    reject(StatusCode::GONE, "推送订阅已失效，请重新开启完成通知。")
}

fn allowed_endpoint(endpoint: &str) -> bool {
    let Ok(uri) = endpoint.parse::<Uri>() else {
        return false;
    };
    uri.scheme_str() == Some("https")
        && uri.port().is_none()
        && uri.host().is_some_and(|host| {
            host == "fcm.googleapis.com"
                || host == "updates.push.services.mozilla.com"
                || host
                    .strip_suffix(".push.apple.com")
                    .is_some_and(|label| !label.is_empty())
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_known_https_push_endpoints_are_accepted() {
        for valid in [
            "https://web.push.apple.com/Q",
            "https://fcm.googleapis.com/fcm/send/example",
            "https://updates.push.services.mozilla.com/wpush/v2/example",
        ] {
            assert!(allowed_endpoint(valid));
        }
        for invalid in [
            "http://web.push.apple.com/Q",
            "https://example.net/Q",
            "https://web.push.apple.com.evil.test/Q",
            "https://web.push.apple.com:123/Q",
            "https://web.push.apple.com@localhost/Q",
        ] {
            assert!(!allowed_endpoint(invalid));
        }
    }
}
