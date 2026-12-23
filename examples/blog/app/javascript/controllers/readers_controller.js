import { Controller } from "@hotwired/stimulus"
import consumer from "channels/consumer"

// How many people are reading the post right now.
export default class extends Controller {
  static targets = ["count"]
  static values = { post: Number }

  connect() {
    this.channel = consumer.subscriptions.create({ channel: "ReadersChannel", id: this.postValue }, {
      received: ({ readers }) => {
        this.countTarget.textContent = readers
        this.element.hidden = false
      }
    })
  }

  disconnect() {
    this.channel.unsubscribe()
  }
}
