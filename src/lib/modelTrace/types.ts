export interface ModelTraceChallenge {
  id: string;
  prompt: string;
  expected_count: number;
}

export interface ModelTraceOutput {
  text: string;
  expected_count: number;
}

export interface ModelTraceCandidate {
  model: string;
  display_name: string;
  probability: number;
  in_library_probability: number;
  profile_similarity: number;
  family: string;
  family_name: string;
}

export interface ModelTraceResult {
  decision: "accept" | "reject";
  accepted_model: string | null;
  accepted_model_name: string;
  prediction: string;
  prediction_name: string;
  probability: number;
  unknown_probability: number;
  used_outputs: number;
  family_prediction_name: string;
  family_probability: number;
  reject_reason: string | null;
  reject_reason_zh: string | null;
  method: string;
  results: ModelTraceCandidate[];
  diagnostics: Array<{
    index: number;
    parsed_numbers: number;
    minimum_numbers: number;
    accepted: boolean;
  }>;
}
