package com.ottiri.app.push

import com.google.firebase.messaging.FirebaseMessagingService
import com.google.firebase.messaging.RemoteMessage

/**
 * The only MESSAGING_EVENT service. FCM data messages are `{p: sealedPayload}` (the Push
 * Gateway's); nothing is shown unless the payload opens.
 */
class PushService : FirebaseMessagingService() {
  override fun onMessageReceived(message: RemoteMessage) {
    val p = message.data["p"] ?: return
    PushHandler.handle(this, p)
  }

  override fun onNewToken(token: String) {
    // The token itself never leaves here: the app reads it again and registers.
    PushState.markTokenChanged(this)
  }
}
