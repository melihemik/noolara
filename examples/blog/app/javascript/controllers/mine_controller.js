import { Controller } from "@hotwired/stimulus"

// Shows what only some users may do. Live updates and cached parts of a page are the same for
// everyone, so they can't leave it out: <div data-controller="mine" data-mine-users-value="[7]" hidden>
// The server doesn't rely on this.
export default class extends Controller {
  static values = { users: Array }

  connect() {
    const user = document.querySelector("meta[name=current-user]").content
    this.element.hidden = !this.usersValue.includes(Number(user))
  }
}
