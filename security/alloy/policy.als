module policy

enum Origin { Hit, NotFound, Delegated, Error, Timeout }
enum Authority { OriginKey, LanKey }
enum Audience { PrivateLAN, PublicDHT }
enum Flag { Yes, No }

one sig Request {
  result: one Origin,
  verified: set Authority,
  publicOptIn, granted, localSource, matchingScope: one Flag,
  admitted: lone Authority,
  disclosed: set Audience
}

// Bounded transitions from origin classification to metadata acceptance
// and optional announcements. A grant is specific to the requested content.
fact Decisions {
  let r = Request |
    (r.result = Hit and OriginKey in r.verified implies r.admitted = OriginKey else
      (r.result = NotFound and LanKey in r.verified implies r.admitted = LanKey
       else no r.admitted))
  all r: Request | {
    some r.disclosed implies some r.admitted
    PrivateLAN in r.disclosed implies r.matchingScope = Yes and r.localSource = Yes
    PublicDHT in r.disclosed implies
      r.publicOptIn = Yes and r.granted = Yes and r.admitted = OriginKey
  }
}

assert Only404 {
  Request.admitted = LanKey implies Request.result = NotFound
}
assert OriginWins {
  Request.result = Hit implies Request.admitted = (OriginKey & Request.verified)
}
assert FailClosed {
  Request.result in Error + Timeout + Delegated implies no Request.admitted
}
assert NoCustomPublication {
  PublicDHT in Request.disclosed implies
    Request.result = Hit and Request.publicOptIn = Yes and Request.granted = Yes
}
assert ConfinedDisclosure {
  PrivateLAN in Request.disclosed implies
    Request.localSource = Yes and Request.matchingScope = Yes
}

// One block represents sixteen slots of the 64-slot provider. An identity
// may consume half. This models saturation by whole blocks only.
sig Actor {}
sig Peer { owner: one Actor }
sig Block { holder: lone Peer }
fact Admission {
  all p: Peer | #(holder.p) <= 2
}
assert Reserve {
  no p: Peer | all s: Block | s.holder = p
}
pred CustomWorks { Request.admitted = LanKey and Request.result = NotFound and PrivateLAN in Request.disclosed }
pred PublicWorks { Request.verified = Authority and PublicDHT in Request.disclosed }
pred Shared { all b: Block | some b.holder }
pred Sybil { one Peer.owner and Shared }

check Only404 for 4
check OriginWins for 4
check FailClosed for 4
check NoCustomPublication for 4
check ConfinedDisclosure for 4
check Reserve for 4 but exactly 4 Block, exactly 2 Peer
run CustomWorks for 4
run PublicWorks for 4
run SharedByTwo { #Peer.owner = 2 and Shared } for 4 but exactly 4 Block, exactly 2 Peer
run Sybil for 4 but exactly 4 Block, exactly 2 Peer

// Floor in PeerServeCounts::admit permits a full Nix batch at small limits.
pred SmallProvider { some p: Peer | #(holder.p) = 1 }
run SmallProvider for 4 but exactly 1 Block, exactly 1 Peer
