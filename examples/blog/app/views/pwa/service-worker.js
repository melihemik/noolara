// Browsers run this even while no page is open. A page has to tell them about it once:
//
// navigator.serviceWorker.register("/service-worker.js")
//
// Show the notifications that the server sends (Web Push):
//
// self.addEventListener("push", (event) => {
//   const { title, options } = event.data.json()
//   event.waitUntil(self.registration.showNotification(title, options))
// })
//
// Go to the page that a notification is about, if it's open already, or open it:
//
// self.addEventListener("notificationclick", (event) => {
//   const { path } = event.notification.data
//   event.notification.close()
//   event.waitUntil(
//     clients.matchAll({ type: "window" }).then((windows) => {
//       const open = windows.find((window) => new URL(window.url).pathname === path)
//       return open ? open.focus() : clients.openWindow(path)
//     })
//   )
// })
