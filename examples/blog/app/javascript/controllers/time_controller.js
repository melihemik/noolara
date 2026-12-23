import { Controller } from "@hotwired/stimulus"

// Shows times on the clock of the reader, also in live updates, which are the same for everyone:
// <time datetime="..." data-controller="time">
export default class extends Controller {
  connect() {
    const format = new Intl.DateTimeFormat(document.documentElement.lang, { dateStyle: "long", timeStyle: "short" })
    this.element.textContent = format.format(new Date(this.element.dateTime))
  }
}
