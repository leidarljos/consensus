@0x9a4d7c2e51b083f1;

# Cap'n Proto wire protocol for ljos-consensus.

struct Ballot {
  agent @0 :Text;
  choice @1 :Text;
}

struct TrustEdge {
  from @0 :Text;
  to @1 :Text;
  weight @2 :Float64;
}

struct NamedFloat {
  name @0 :Text;
  value @1 :Float64;
}

struct Cluster {
  agents @0 :List(Text);
  position @1 :List(Float64);
}

struct Outcome {
  options @0 :List(Text);
  shares @1 :List(Float64);
  rounds @2 :UInt64;
  settled @3 :Bool;
  converged @4 :Bool;
  residual @5 :Float64;
  engine @6 :Text;
  polarization @7 :Float64;
  disagreement @8 :Float64;
  agents @9 :List(Text);
  influence @10 :List(Float64);
  effectiveVoters @11 :Float64;
  margin @12 :Float64;
  tie @13 :Bool;
  clusters @14 :List(Cluster);
  hasNote @15 :Bool;
  note @16 :Text;
}

struct Prediction {
  agent @0 :Text;
  expect @1 :List(NamedFloat);
}

struct Surprise {
  options @0 :List(Text);
  actual @1 :List(Float64);
  predicted @2 :List(Float64);
  surprise @3 :List(Float64);
  margin @4 :Float64;
  tie @5 :Bool;
  hasAnswer @6 :Bool;
  answer @7 :Text;
  predictors @8 :UInt64;
  ignored @9 :List(Text);
}

struct FloatRow {
  values @0 :List(Float64);
}

struct CountRow {
  values @0 :List(UInt64);
}

struct Correlation {
  agents @0 :List(Text);
  rho @1 :List(FloatRow);
  shared @2 :List(CountRow);
  gate @3 :Float64;
  discount @4 :List(NamedFloat);
  effectiveVoters @5 :Float64;
  independentVoters @6 :Float64;
  items @7 :UInt64;
  named @8 :UInt64;
}

struct ReputationResult {
  alpha @0 :Float64;
  converged @1 :Bool;
  rounds @2 :UInt64;
  standing @3 :List(NamedFloat);
  unrated @4 :List(Text);
}

struct ReliabilityResult {
  items @0 :UInt64;
  rounds @1 :UInt64;
  accuracy @2 :List(NamedFloat);
}

struct RoundsReport {
  agents @0 :UInt64;
  bound @1 :Float64;
  tol @2 :Float64;
  hasPredictedRounds @3 :Bool;
  predictedRounds @4 :UInt64;
  hasNote @5 :Bool;
  note @6 :Text;
}

struct SettleRequest {
  ballots @0 :List(Ballot);
  trust @1 :List(TrustEdge);
  selfWeight @2 :Float64;
  constantSelfTrust @3 :Bool;
  susceptibility @4 :Float64;
  anchors @5 :List(NamedFloat);
  discount @6 :List(NamedFloat);
  hasEpsilon @7 :Bool;
  epsilon @8 :Float64;
  epsilons @9 :List(NamedFloat);
  hasMaxIter @10 :Bool;
  maxIter @11 :UInt64;
  hasTol @12 :Bool;
  tol @13 :Float64;
  engine @14 :Text;
}
