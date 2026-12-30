"use strict";

self.addEventListener('push', event => {
 let path = '/';
 try {
  const candidate = event.data?.json().path;
  if (typeof candidate === 'string' && /^\/\?session=[a-f0-9]{16}$/.test(candidate)) path = candidate;
 } catch {} // Safari requires every push to display a notification.
 event.waitUntil(self.registration.showNotification('客服小祥已经完成工作', {data:{path}}));
});

self.addEventListener('notificationclick', event => {
 event.notification.close();
 const path = event.notification.data?.path;
 const url = typeof path === 'string' && /^\/\?session=[a-f0-9]{16}$/.test(path) ? path : '/';
 event.waitUntil(self.clients.openWindow(url));
});
